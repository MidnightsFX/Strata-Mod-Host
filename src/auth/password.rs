//! Accounts with an email address and a password: sign-up with a verification link, sign-in,
//! forgotten passwords, and changing the address or password.

use std::sync::{Arc, LazyLock};

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use maud::html;
use serde::Deserialize;
use tracing::{error, info};

use super::{
    ClientIp, MaybeViewer, SigninQuery, Viewer, check_form, effective_state, hash_secret, is_username, random_secret,
    require, safe_next, see_other, sign_out_others, signin_form, start_session,
};
use crate::config::Signups;
use crate::db::{self, CreateError, EmailPurpose, NewAccount, UserState, is_unique_violation};
use crate::pages;
use crate::server::AppState;

const SIGNIN_FAILURES: usize = 10;
const MAILS_PER_IP: usize = 10;
const MAILS_PER_ADDRESS: usize = 3;
const VERIFY_SECS: i64 = 24 * 3600;
const RESET_SECS: i64 = 3600;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/signup/", get(signup_page).post(signup))
        .route("/verify/{code}/", get(verify))
        .route("/forgot/", get(forgot_page).post(forgot))
        .route("/reset/{code}/", get(reset_page).post(reset))
        .route("/account/password", post(change_password))
        .route("/account/email", post(change_email))
}

/// Hashed once, so a sign-in for an unknown address takes as long as one with a wrong password.
static DUMMY_HASH: LazyLock<String> = LazyLock::new(|| {
    Argon2::default().hash_password(b"no account has this password").map(|h| h.to_string()).unwrap_or_default()
});

pub async fn hash_password(password: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        Argon2::default().hash_password(password.as_bytes()).map(|h| h.to_string()).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

pub async fn password_matches(hash: Option<String>, password: String) -> bool {
    tokio::task::spawn_blocking(move || {
        let real = hash.is_some();
        let hash = hash.unwrap_or_else(|| DUMMY_HASH.clone());
        let ok =
            PasswordHash::new(&hash).is_ok_and(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok());
        real && ok
    })
    .await
    .unwrap_or(false)
}

pub fn normalize_email(s: &str) -> Option<String> {
    let email = s.trim().to_lowercase();
    (email.len() <= 254 && email.parse::<lettre::Address>().is_ok()).then_some(email)
}

fn password_ok(p: &str) -> bool {
    (10..=256).contains(&p.chars().count())
}

const PASSWORD_RULE: &str = "Passwords must be 10 to 256 characters long.";

fn enabled(state: &AppState) -> bool {
    state.config.auth.password.is_some()
}

fn off(state: &AppState, viewer: Option<&Viewer>) -> Response {
    pages::not_found(state, viewer, "Password accounts are not enabled on this server.")
}

fn too_many(state: &AppState) -> Response {
    let message = "Too many emails were requested from your connection. Please wait 15 minutes and try again.";
    pages::message(state, None, StatusCode::TOO_MANY_REQUESTS, "Please wait", message)
}

/// Counts an email request against the client and the address; false when either is over its limit.
fn allow_mail(state: &AppState, ip: &str, address: Option<&str>) -> bool {
    let ip_key = format!("mail-ip:{ip}");
    let address_key = address.map(|a| format!("mail-to:{a}"));
    if state.limiter.count(&ip_key) >= MAILS_PER_IP
        || address_key.as_ref().is_some_and(|k| state.limiter.count(k) >= MAILS_PER_ADDRESS)
    {
        return false;
    }
    state.limiter.record(&ip_key);
    if let Some(k) = address_key {
        state.limiter.record(&k);
    }
    true
}

fn send_link(state: &AppState, user_id: i64, purpose: EmailPurpose, address: &str) -> Result<(), String> {
    let code = random_secret();
    let (secs, path) = match purpose {
        EmailPurpose::Verify => (VERIFY_SECS, format!("/verify/{code}/")),
        EmailPurpose::Reset => (RESET_SECS, format!("/reset/{code}/")),
    };
    state
        .db
        .create_email_token(&hash_secret(&code), user_id, purpose, address, db::now() + secs)
        .map_err(|e| e.to_string())?;
    let site = &state.config.site_name;
    let link = state.urls.path(&path);
    let (subject, body) = match purpose {
        EmailPurpose::Verify => (
            format!("Confirm your email address for {site}"),
            format!(
                "Open this link to confirm your email address for {site}:\n\n{link}\n\nThe link works for 24 hours. If you did not ask for this, ignore this email."
            ),
        ),
        EmailPurpose::Reset => (
            format!("Reset your {site} password"),
            format!(
                "Open this link to choose a new password for {site}:\n\n{link}\n\nThe link works for an hour. If you did not ask for this, ignore this email; your password stays the same."
            ),
        ),
    };
    state.mailer.send(address, &subject, body);
    Ok(())
}

fn check_email_page(state: &AppState, address: &str) -> Response {
    let body = html! {
        h1 { "Check your email" }
        p { "We sent a link to " strong { (address) } ". Open it to confirm your address, then sign in." }
        p.muted { "The link works for 24 hours." }
    };
    pages::private_page(state, None, "Check your email", body)
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SigninForm {
    email: String,
    password: String,
    next: String,
}

pub async fn signin(
    State(state): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Form(form): Form<SigninForm>,
) -> Response {
    if !enabled(&state) {
        return off(&state, None);
    }
    if let Err(res) = check_form(&state, &headers, None, "") {
        return res;
    }
    let email = form.email.trim().to_lowercase();
    let again =
        |error: &str, status: StatusCode| signin_form(&state, Some(&form.next), None, Some(error), &email, status);
    let (account_key, ip_key) = (format!("signin:{email}"), format!("signin-ip:{ip}"));
    if state.limiter.count(&account_key) >= SIGNIN_FAILURES || state.limiter.count(&ip_key) >= SIGNIN_FAILURES {
        return again("Too many failed sign-ins. Please wait 15 minutes and try again.", StatusCode::TOO_MANY_REQUESTS);
    }
    let identity = match state.db.identity(&format!("email:{email}")) {
        Ok(found) => found,
        Err(e) => {
            error!("sign-in lookup failed: {e}");
            return again("Something went wrong. Please try again.", StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let hash = identity.as_ref().and_then(|i| i.password_hash.clone());
    let matched = password_matches(hash, form.password.clone()).await;
    let Some(identity) = identity.filter(|_| matched) else {
        state.limiter.record(&account_key);
        state.limiter.record(&ip_key);
        return again("Wrong email or password.", StatusCode::UNAUTHORIZED);
    };
    state.limiter.clear(&account_key);
    let user = match state.db.user(identity.user_id) {
        Ok(Some(user)) => user,
        _ => return again("Something went wrong. Please try again.", StatusCode::INTERNAL_SERVER_ERROR),
    };
    if effective_state(&state, &user) == UserState::Disabled {
        return again("This account is disabled.", StatusCode::FORBIDDEN);
    }
    if identity.verified.is_none() {
        if allow_mail(&state, &ip, Some(&email))
            && let Err(e) = send_link(&state, user.id, EmailPurpose::Verify, &email)
        {
            error!("creating a verification link failed: {e}");
        }
        return again(
            "Confirm your email address first: open the link we emailed you. We have sent a new one.",
            StatusCode::FORBIDDEN,
        );
    }
    match start_session(&state, user.id) {
        Ok(cookie) => {
            info!(username = %user.username, "signed in with a password");
            see_other(&state, &safe_next(Some(&form.next)), vec![cookie])
        }
        Err(res) => res,
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SignupForm {
    username: String,
    email: String,
    password: String,
    invite: String,
}

fn signup_form(state: &AppState, form: &SignupForm, error: Option<&str>, status: StatusCode) -> Response {
    let invite_only = state.config.signups == Signups::Invite;
    let body = html! {
        h1 { "Create an account" }
        @if invite_only && form.invite.is_empty() {
            p.notice { "This server is invite only. Use the link from your invite to sign up." }
        }
        @if let Some(e) = error { p.error { (e) } }
        form.stack method="post" action=(state.urls.path("/signup/")) {
            input type="hidden" name="invite" value=(form.invite);
            label { "Username" input name="username" value=(form.username) required minlength="3" maxlength="32" pattern="[A-Za-z0-9_]+" autocomplete="username"; }
            label { "Email" input type="email" name="email" value=(form.email) required autocomplete="email"; }
            label { "Password " span.muted { "(10 characters or more)" } input type="password" name="password" required minlength="10" maxlength="256" autocomplete="new-password"; }
            button type="submit" { "Create account" }
        }
        @if state.config.signups == Signups::Approval {
            p.muted { "An admin approves new accounts before they can upload." }
        }
        p { a href=(state.urls.path("/signin/")) { "Sign in instead" } }
    };
    let mut res = pages::private_page(state, None, "Create an account", body);
    *res.status_mut() = status;
    res
}

async fn signup_page(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    query: Result<Query<SigninQuery>, QueryRejection>,
) -> Response {
    if !enabled(&state) {
        return off(&state, viewer.as_ref());
    }
    if viewer.is_some() {
        return see_other(&state, "/account/", Vec::new());
    }
    let invite = query.ok().and_then(|Query(q)| q.invite).unwrap_or_default();
    signup_form(&state, &SignupForm { invite, ..Default::default() }, None, StatusCode::OK)
}

async fn signup(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Form(form): Form<SignupForm>,
) -> Response {
    if !enabled(&state) {
        return off(&state, viewer.as_ref());
    }
    if viewer.is_some() {
        return see_other(&state, "/account/", Vec::new());
    }
    if let Err(res) = check_form(&state, &headers, None, "") {
        return res;
    }
    let again = |error: &str| signup_form(&state, &form, Some(error), StatusCode::UNPROCESSABLE_ENTITY);
    let Some(email) = normalize_email(&form.email) else { return again("Enter a valid email address.") };
    if !is_username(&form.username) {
        return again("Usernames are 3 to 32 letters, digits or _.");
    }
    if !password_ok(&form.password) {
        return again(PASSWORD_RULE);
    }
    let key = format!("email:{email}");
    let admin = state.config.admins.contains(&key);
    let invite_hash = Some(form.invite.as_str()).filter(|i| !i.is_empty()).map(hash_secret);
    let invited = match &invite_hash {
        Some(hash) => state.db.invite_open(hash).unwrap_or(false),
        None => false,
    };
    if invite_hash.is_some() && !invited {
        return again("That invite has been used or has expired.");
    }
    if state.config.signups == Signups::Invite && !admin && !invited {
        return again("This server is invite only. Ask an admin for an invite link.");
    }
    if !allow_mail(&state, &ip, Some(&email)) {
        return too_many(&state);
    }
    match state.db.identity(&key) {
        Ok(Some(_)) => {
            // Saying so would tell anyone which addresses have accounts; the owner hears it instead.
            let site = &state.config.site_name;
            let body = format!(
                "Someone tried to create an account at {site} with this email address, which already has one.\n\n\
                 Sign in: {}\nForgot your password? {}\n\nIf this was not you, ignore this email.",
                state.urls.path("/signin/"),
                state.urls.path("/forgot/")
            );
            state.mailer.send(&email, &format!("You already have a {site} account"), body);
            return check_email_page(&state, &email);
        }
        Ok(None) => {}
        Err(e) => {
            error!("sign-up lookup failed: {e}");
            return again("Something went wrong. Please try again.");
        }
    }
    if state.db.user_by_name(&form.username).ok().flatten().is_some() {
        return again("That username is taken.");
    }
    let hash = match hash_password(form.password.clone()).await {
        Ok(hash) => hash,
        Err(e) => {
            error!("hashing a password failed: {e}");
            return again("Something went wrong. Please try again.");
        }
    };
    let account = NewAccount {
        username: &form.username,
        state: if admin || invited { UserState::Active } else { UserState::Pending },
        key: &key,
        display: &email,
        password_hash: Some(&hash),
        invite_hash: invite_hash.as_deref().filter(|_| invited),
    };
    let user = match state.db.create_account(&account) {
        Ok(user) => user,
        Err(CreateError::IdentityTaken) => return check_email_page(&state, &email),
        Err(CreateError::InviteGone) => return again("That invite has been used or has expired."),
        Err(CreateError::Db(e)) => {
            error!("creating an account failed: {e}");
            return again("Something went wrong. Please try again.");
        }
    };
    info!(username = %user.username, state = user.state.as_str(), "password account created");
    if let Err(e) = send_link(&state, user.id, EmailPurpose::Verify, &email) {
        error!("creating a verification link failed: {e}");
    }
    check_email_page(&state, &email)
}

async fn verify(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path(code): Path<String>,
) -> Response {
    let title = "Confirm email";
    let taken = match state.db.take_email_token(&hash_secret(&code), EmailPurpose::Verify) {
        Ok(taken) => taken,
        Err(e) => {
            error!("reading an email link failed: {e}");
            return pages::message(
                &state,
                viewer.as_ref(),
                StatusCode::INTERNAL_SERVER_ERROR,
                title,
                "Please try again.",
            );
        }
    };
    let Some((user_id, address)) = taken else {
        let message = "This link has been used or has expired. Signing in sends a new one.";
        return pages::message(&state, viewer.as_ref(), StatusCode::GONE, title, message);
    };
    match state.db.verify_email(user_id, &address) {
        Ok(true) => {
            info!(user_id, "email address confirmed");
            let next = if viewer.is_some() { ("/account/", "Back to your account") } else { ("/signin/", "Sign in") };
            let body = html! {
                h1 { "Email address confirmed" }
                p { (address) " is confirmed." }
                p { a.button href=(state.urls.path(next.0)) { (next.1) } }
            };
            pages::private_page(&state, viewer.as_ref(), title, body)
        }
        Ok(false) => {
            pages::message(&state, viewer.as_ref(), StatusCode::GONE, title, "That account has no email sign-in.")
        }
        Err(e) if is_unique_violation(&e) => {
            let message = "Another account uses that address now, so it was not changed.";
            pages::message(&state, viewer.as_ref(), StatusCode::CONFLICT, title, message)
        }
        Err(e) => {
            error!("confirming an address failed: {e}");
            pages::message(&state, viewer.as_ref(), StatusCode::INTERNAL_SERVER_ERROR, title, "Please try again.")
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ForgotForm {
    email: String,
}

async fn forgot_page(State(state): State<Arc<AppState>>, MaybeViewer(viewer): MaybeViewer) -> Response {
    if !enabled(&state) {
        return off(&state, viewer.as_ref());
    }
    let body = html! {
        h1 { "Forgot your password?" }
        p { "Enter your account's email address and we will send you a link to choose a new password." }
        form.stack method="post" action=(state.urls.path("/forgot/")) {
            label { "Email" input type="email" name="email" required autocomplete="email"; }
            button type="submit" { "Send the link" }
        }
    };
    pages::private_page(&state, viewer.as_ref(), "Forgot your password?", body)
}

async fn forgot(
    State(state): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Form(form): Form<ForgotForm>,
) -> Response {
    if !enabled(&state) {
        return off(&state, None);
    }
    if let Err(res) = check_form(&state, &headers, None, "") {
        return res;
    }
    if let Some(email) = normalize_email(&form.email) {
        if !allow_mail(&state, &ip, Some(&email)) {
            return too_many(&state);
        }
        let identity = state.db.identity(&format!("email:{email}")).ok().flatten();
        let user = identity.and_then(|i| state.db.user(i.user_id).ok().flatten());
        if let Some(user) = user.filter(|u| u.state != UserState::Disabled)
            && let Err(e) = send_link(&state, user.id, EmailPurpose::Reset, &email)
        {
            error!("creating a reset link failed: {e}");
        }
    }
    // The same answer whether or not the address has an account.
    let body = html! {
        h1 { "Check your email" }
        p { "If an account uses that address, we sent it a link to choose a new password. The link works for an hour." }
    };
    pages::private_page(&state, None, "Check your email", body)
}

fn reset_form(state: &AppState, code: &str, error: Option<&str>, status: StatusCode) -> Response {
    let body = html! {
        h1 { "Choose a new password" }
        @if let Some(e) = error { p.error { (e) } }
        form.stack method="post" action=(state.urls.path(&format!("/reset/{code}/"))) {
            label { "New password " span.muted { "(10 characters or more)" } input type="password" name="password" required minlength="10" maxlength="256" autocomplete="new-password"; }
            button type="submit" { "Change password" }
        }
    };
    let mut res = pages::private_page(state, None, "Choose a new password", body);
    *res.status_mut() = status;
    res
}

fn link_gone(state: &AppState) -> Response {
    let message = "This link has been used or has expired. Ask for a new one on the Forgot password page.";
    pages::message(state, None, StatusCode::GONE, "Reset password", message)
}

async fn reset_page(State(state): State<Arc<AppState>>, Path(code): Path<String>) -> Response {
    if !enabled(&state) {
        return off(&state, None);
    }
    match state.db.email_token(&hash_secret(&code), EmailPurpose::Reset) {
        Ok(Some(_)) => reset_form(&state, &code, None, StatusCode::OK),
        _ => link_gone(&state),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ResetForm {
    password: String,
}

async fn reset(
    State(state): State<Arc<AppState>>,
    Path(code): Path<String>,
    headers: HeaderMap,
    Form(form): Form<ResetForm>,
) -> Response {
    if !enabled(&state) {
        return off(&state, None);
    }
    if let Err(res) = check_form(&state, &headers, None, "") {
        return res;
    }
    if !password_ok(&form.password) {
        return reset_form(&state, &code, Some(PASSWORD_RULE), StatusCode::UNPROCESSABLE_ENTITY);
    }
    let Ok(Some((user_id, address))) = state.db.take_email_token(&hash_secret(&code), EmailPurpose::Reset) else {
        return link_gone(&state);
    };
    let key = format!("email:{address}");
    if state.db.identity(&key).ok().flatten().is_none_or(|i| i.user_id != user_id) {
        return link_gone(&state);
    }
    let hash = match hash_password(form.password).await {
        Ok(hash) => hash,
        Err(e) => {
            error!("hashing a password failed: {e}");
            return reset_form(&state, &code, Some("Something went wrong. Please try again."), StatusCode::OK);
        }
    };
    // Opening the emailed link proves the address, so it counts as confirmed.
    let saved = state
        .db
        .set_password(&key, &hash)
        .and_then(|()| state.db.verify_email(user_id, &address))
        .and_then(|_| state.db.delete_sessions(user_id, None));
    if let Err(e) = saved {
        error!("resetting a password failed: {e}");
        return pages::message(&state, None, StatusCode::INTERNAL_SERVER_ERROR, "Reset password", "Please try again.");
    }
    info!(user_id, "password reset; every session signed out");
    let body = html! {
        h1 { "Password changed" }
        p { "Your password has been changed, and every device signed in to your account has been signed out." }
        p { a.button href=(state.urls.path("/signin/")) { "Sign in" } }
    };
    pages::private_page(&state, None, "Password changed", body)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PasswordChange {
    csrf: String,
    current: String,
    password: String,
}

async fn change_password(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    headers: HeaderMap,
    Form(form): Form<PasswordChange>,
) -> Response {
    let viewer = match require(&state, viewer, "/account/") {
        Ok(v) => v,
        Err(res) => return res,
    };
    if let Err(res) = check_form(&state, &headers, Some(&viewer), &form.csrf) {
        return res;
    }
    let identity =
        state.db.identities(viewer.user.id).ok().and_then(|ids| ids.into_iter().find(|i| i.email().is_some()));
    let Some(identity) = identity else { return see_other(&state, "/account/?n=no-password", Vec::new()) };
    if !password_matches(identity.password_hash.clone(), form.current).await {
        return see_other(&state, "/account/?n=wrong-password", Vec::new());
    }
    if !password_ok(&form.password) {
        return see_other(&state, "/account/?n=bad-password", Vec::new());
    }
    let saved = match hash_password(form.password).await {
        Ok(hash) => state.db.set_password(&identity.key, &hash).map_err(|e| e.to_string()),
        Err(e) => Err(e),
    };
    if let Err(e) = saved {
        error!("changing a password failed: {e}");
        return pages::message(
            &state,
            Some(&viewer),
            StatusCode::INTERNAL_SERVER_ERROR,
            "Password",
            "Please try again.",
        );
    }
    sign_out_others(&state, &viewer);
    see_other(&state, "/account/?n=password-changed", Vec::new())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EmailChange {
    csrf: String,
    email: String,
    password: String,
}

async fn change_email(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Form(form): Form<EmailChange>,
) -> Response {
    let viewer = match require(&state, viewer, "/account/") {
        Ok(v) => v,
        Err(res) => return res,
    };
    if let Err(res) = check_form(&state, &headers, Some(&viewer), &form.csrf) {
        return res;
    }
    let identity =
        state.db.identities(viewer.user.id).ok().and_then(|ids| ids.into_iter().find(|i| i.email().is_some()));
    let Some(identity) = identity else { return see_other(&state, "/account/?n=no-password", Vec::new()) };
    if !password_matches(identity.password_hash.clone(), form.password).await {
        return see_other(&state, "/account/?n=wrong-password", Vec::new());
    }
    let Some(email) = normalize_email(&form.email) else {
        return see_other(&state, "/account/?n=bad-email", Vec::new());
    };
    if state.db.identity(&format!("email:{email}")).ok().flatten().is_some() {
        return see_other(&state, "/account/?n=email-taken", Vec::new());
    }
    if !allow_mail(&state, &ip, Some(&email)) {
        return see_other(&state, "/account/?n=too-many", Vec::new());
    }
    if let Err(e) = send_link(&state, viewer.user.id, EmailPurpose::Verify, &email) {
        error!("creating a verification link failed: {e}");
        return pages::message(&state, Some(&viewer), StatusCode::INTERNAL_SERVER_ERROR, "Email", "Please try again.");
    }
    see_other(&state, "/account/?n=email-sent", Vec::new())
}

#[cfg(test)]
mod tests {
    use crate::config::Signups;
    use crate::db::UserState;
    use crate::testutil::*;

    const EMAIL: &str = "modder@example.com";
    const PASSWORD: &str = "correct horse battery";

    async fn server(edit: impl FnOnce(&mut crate::config::Config)) -> TestServer {
        TestServer::new(
            |c| {
                accounts_on(c);
                edit(c);
            },
            &[],
        )
        .await
    }

    async fn sign_up(s: &TestServer, username: &str, email: &str, invite: &str) -> TestResponse {
        let fields = [("username", username), ("email", email), ("password", PASSWORD), ("invite", invite)];
        s.post_form("/signup/", None, &fields).await
    }

    async fn sign_in(s: &TestServer, email: &str, password: &str) -> TestResponse {
        s.post_form("/signin/", None, &[("email", email), ("password", password), ("next", "/upload/")]).await
    }

    async fn verify(s: &TestServer, email: &str) {
        let mail = s.last_mail_to(email);
        let path = link(&mail.body, "http://modhost.test/verify/").replace("http://modhost.test", "");
        let res = s.get(&path).await;
        assert_eq!(res.status, 200, "{}", res.text());
        assert_eq!(s.get(&path).await.status, 410, "verify links work once");
    }

    #[tokio::test]
    async fn sign_up_confirm_and_sign_in() {
        let s = server(|_| {}).await;
        let res = sign_up(&s, "modder", "Modder@Example.com", "").await;
        assert_eq!(res.status, 200, "{}", res.text());
        assert!(res.text().contains("Check your email"));

        assert_eq!(sign_in(&s, EMAIL, PASSWORD).await.status, 403, "not confirmed yet");
        assert_eq!(s.mails().iter().filter(|m| m.to == EMAIL).count(), 2, "signing in sends a fresh link");
        verify(&s, EMAIL).await;

        let res = sign_in(&s, "MODDER@example.com", PASSWORD).await;
        assert_eq!(res.status, 303, "{}", res.text());
        assert_eq!(res.location(), "http://modhost.test/upload/");
        let user = s.state.db.user_by_name("modder").unwrap().unwrap();
        assert_eq!(user.state, UserState::Pending);

        // The address is taken: same answer, and the owner gets a note instead of a second account.
        let again = sign_up(&s, "someone", EMAIL, "").await;
        assert_eq!(again.status, 200);
        assert!(s.last_mail_to(EMAIL).subject.contains("already have"));
        assert!(s.state.db.user_by_name("someone").unwrap().is_none());

        let bad = sign_up(&s, "x", "new@example.com", "").await;
        assert_eq!(bad.status, 422);
        let short = s
            .post_form("/signup/", None, &[("username", "newbie"), ("email", "new@example.com"), ("password", "short")])
            .await;
        assert_eq!(short.status, 422);
    }

    #[tokio::test]
    async fn wrong_passwords_are_limited() {
        let s = server(|_| {}).await;
        sign_up(&s, "modder", EMAIL, "").await;
        verify(&s, EMAIL).await;
        for _ in 0..10 {
            assert_eq!(sign_in(&s, EMAIL, "wrong password!").await.status, 401);
        }
        assert_eq!(sign_in(&s, EMAIL, PASSWORD).await.status, 429, "even the right password waits");
        assert_eq!(sign_in(&s, "nobody@example.com", "whatever12").await.status, 429, "the same client is limited");
    }

    #[tokio::test]
    async fn forms_from_another_site_are_refused() {
        let s = server(|_| {}).await;
        let req = axum::http::Request::post("/signin/")
            .header("origin", "https://evil.example")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(axum::body::Body::from(format!("email={EMAIL}&password=x")))
            .unwrap();
        assert_eq!(s.send(req).await.status, 403);
    }

    #[tokio::test]
    async fn reset_works_once_and_signs_out_everywhere() {
        let s = server(|_| {}).await;
        sign_up(&s, "modder", EMAIL, "").await;
        let user = s.state.db.user_by_name("modder").unwrap().unwrap();
        let old = s.session(user.id);
        assert_eq!(s.get_as("/account/", &old).await.status, 200);

        let unknown = s.post_form("/forgot/", None, &[("email", "nobody@example.com")]).await;
        let known = s.post_form("/forgot/", None, &[("email", EMAIL)]).await;
        assert_eq!((unknown.status.as_u16(), known.status.as_u16()), (200, 200));
        assert_eq!(unknown.text().replace("nobody@example.com", ""), known.text().replace(EMAIL, ""));
        assert!(s.mails().iter().all(|m| m.to != "nobody@example.com"));

        let mail = s.last_mail_to(EMAIL);
        let path = link(&mail.body, "http://modhost.test/reset/").replace("http://modhost.test", "");
        assert_eq!(s.get(&path).await.status, 200);
        let new_password = "a brand new password";
        let res = s.post_form(&path, None, &[("password", new_password)]).await;
        assert_eq!(res.status, 200, "{}", res.text());
        assert_eq!(s.post_form(&path, None, &[("password", new_password)]).await.status, 410, "single use");

        assert_eq!(s.get_as("/account/", &old).await.status, 303, "the old session is gone");
        assert_eq!(sign_in(&s, EMAIL, PASSWORD).await.status, 401);
        // Opening the reset link proved the address, so no separate confirmation is needed.
        assert_eq!(sign_in(&s, EMAIL, new_password).await.status, 303);
    }

    #[tokio::test]
    async fn expired_links_are_refused() {
        let s = server(|_| {}).await;
        sign_up(&s, "modder", EMAIL, "").await;
        let user = s.state.db.user_by_name("modder").unwrap().unwrap();
        let code = "c".repeat(64);
        let hash = crate::auth::hash_secret(&code);
        s.state
            .db
            .create_email_token(&hash, user.id, crate::db::EmailPurpose::Reset, EMAIL, crate::db::now() - 1)
            .unwrap();
        assert_eq!(s.get(&format!("/reset/{code}/")).await.status, 410);
        assert_eq!(
            s.post_form(&format!("/reset/{code}/"), None, &[("password", "a brand new password")]).await.status,
            410
        );
    }

    #[tokio::test]
    async fn invite_only_sign_up() {
        let s = server(|c| {
            c.signups = Signups::Invite;
            c.admins = vec!["email:boss@example.com".into()];
        })
        .await;
        let res = sign_up(&s, "modder", EMAIL, "").await;
        assert_eq!(res.status, 422);
        assert!(s.state.db.user_by_name("modder").unwrap().is_none());

        // An admin's own address needs no invite.
        assert_eq!(sign_up(&s, "boss", "boss@example.com", "").await.status, 200);
        let boss = s.state.db.user_by_name("boss").unwrap().unwrap();
        assert_eq!(boss.state, UserState::Active);

        let code = "d".repeat(64);
        s.state.db.create_invite(&crate::auth::hash_secret(&code), boss.id, "", crate::db::now() + 60).unwrap();
        assert_eq!(sign_up(&s, "modder", EMAIL, &code).await.status, 200);
        assert_eq!(s.state.db.user_by_name("modder").unwrap().unwrap().state, UserState::Active);
        assert_eq!(sign_up(&s, "second", "second@example.com", &code).await.status, 422, "invites work once");
    }

    #[tokio::test]
    async fn change_password_needs_the_current_one() {
        let s = server(|_| {}).await;
        sign_up(&s, "modder", EMAIL, "").await;
        verify(&s, EMAIL).await;
        let user = s.state.db.user_by_name("modder").unwrap().unwrap();
        let (here, elsewhere) = (s.session(user.id), s.session(user.id));

        let wrong = s
            .post_form(
                "/account/password",
                Some(&here),
                &[("current", "not it at all"), ("password", "next password 1")],
            )
            .await;
        assert!(wrong.location().ends_with("n=wrong-password"));
        let ok = s
            .post_form("/account/password", Some(&here), &[("current", PASSWORD), ("password", "next password 1")])
            .await;
        assert!(ok.location().ends_with("n=password-changed"), "{}", ok.location());
        assert_eq!(s.get_as("/account/", &here).await.status, 200, "this session stays");
        assert_eq!(s.get_as("/account/", &elsewhere).await.status, 303, "other sessions end");
        assert_eq!(sign_in(&s, EMAIL, "next password 1").await.status, 303);

        let no_csrf =
            s.post_form("/account/password", None, &[("current", "next password 1"), ("password", "x")]).await;
        assert_eq!(no_csrf.status, 303, "a form without the session cookie is sent to sign in");
    }
}
