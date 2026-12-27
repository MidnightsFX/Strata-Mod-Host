//! Signing in: sessions, CSRF checks, rate limits, and the sign-in flow shared by Steam, Discord and GitHub.
//! Password accounts are in `password`.

pub mod oauth;
pub mod password;
pub mod steam;

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{ConnectInfo, Form, FromRequestParts, Path, Query, RawQuery, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use maud::{Markup, html};
use serde::Deserialize;
use tracing::{error, info, warn};

use crate::config::{Signups, constant_time_eq};
use crate::db::{self, CreateError, NewAccount, Role, Team, User, UserState};
use crate::index::sha256_hex;
use crate::pages;
use crate::server::AppState;

pub const SESSION_COOKIE: &str = "strata_mod_host_session";
const AUTH_COOKIE: &str = "strata_mod_host_auth";
const SESSION_DAYS: i64 = 30;
const AUTH_START_SECS: i64 = 600;
const RATE_WINDOW_SECS: i64 = 15 * 60;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/signin/", get(signin_page).post(password::signin))
        .route("/signout", post(signout))
        .route("/invite/{code}/", get(invite_page))
        .route("/auth/{provider}/", get(start))
        .route("/auth/{provider}/callback", get(callback))
        .merge(password::routes())
}

/// 32 random bytes as hex: session cookies, API tokens, invite codes and email links.
pub fn random_secret() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the operating system provides random bytes");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hash_secret(secret: &str) -> String {
    sha256_hex(secret.as_bytes())
}

/// The signed-in person on this request.
pub struct Viewer {
    pub user: User,
    pub csrf: String,
    session_hash: String,
    pub is_admin: bool,
    pub teams: Vec<(Team, Role)>,
}

impl Viewer {
    pub fn active(&self) -> bool {
        self.user.state == UserState::Active
    }

    pub fn team_names(&self) -> Vec<String> {
        self.teams.iter().map(|(t, _)| t.name.clone()).collect()
    }

    pub fn member_of(&self, team: &str) -> bool {
        self.active() && self.teams.iter().any(|(t, _)| t.name == team)
    }

    pub fn owns(&self, team: &str) -> bool {
        self.active() && self.teams.iter().any(|(t, role)| t.name == team && *role == Role::Owner)
    }
}

pub struct MaybeViewer(pub Option<Viewer>);

impl FromRequestParts<Arc<AppState>> for MaybeViewer {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &Arc<AppState>) -> Result<Self, Self::Rejection> {
        Ok(MaybeViewer(load_viewer(state, &parts.headers)))
    }
}

fn load_viewer(state: &AppState, headers: &HeaderMap) -> Option<Viewer> {
    if !state.config.sign_in_enabled() {
        return None;
    }
    let secret = read_cookie(headers, SESSION_COOKIE)?;
    let session_hash = hash_secret(&secret);
    let (mut user, csrf) = match state.db.session(&session_hash) {
        Ok(found) => found?,
        Err(e) => {
            error!("reading the session failed: {e}");
            return None;
        }
    };
    user.state = effective_state(state, &user);
    if user.state == UserState::Disabled {
        return None;
    }
    let is_admin = is_admin(state, user.id);
    let teams = state.db.teams_of(user.id).unwrap_or_else(|e| {
        error!("reading teams failed: {e}");
        Vec::new()
    });
    Some(Viewer { user, csrf, session_hash, is_admin, teams })
}

pub fn is_admin(state: &AppState, user_id: i64) -> bool {
    let admins = &state.config.admins;
    !admins.is_empty()
        && state.db.identities(user_id).is_ok_and(|ids| {
            ids.iter().any(|i| (i.email().is_none() || i.verified.is_some()) && admins.contains(&i.key))
        })
}

/// Admins listed in the config are approved however their account started.
pub fn approved_state(state: &AppState, user: &User) -> UserState {
    if user.state == UserState::Pending && is_admin(state, user.id) { UserState::Active } else { user.state }
}

/// `approved_state`, saving an admin's approval to the account.
pub fn effective_state(state: &AppState, user: &User) -> UserState {
    let approved = approved_state(state, user);
    if approved != user.state
        && let Err(e) = state.db.set_state(user.id, approved)
    {
        error!("approving admin {} failed: {e}", user.username);
    }
    approved
}

pub fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

fn cookie(state: &AppState, name: &str, value: &str, max_age: i64) -> HeaderValue {
    let secure = if state.config.public_url.starts_with("https://") { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{name}={value}; Max-Age={max_age}; Path=/; HttpOnly; SameSite=Lax{secure}"))
        .expect("cookie values are hex")
}

/// A 303 to a page of this site, given by its path.
pub fn see_other(state: &AppState, path: &str, cookies: Vec<HeaderValue>) -> Response {
    redirect(&state.urls.path(path), cookies)
}

fn redirect(location: &str, cookies: Vec<HeaderValue>) -> Response {
    let mut res = (StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response();
    for c in cookies {
        res.headers_mut().append(header::SET_COOKIE, c);
    }
    res
}

pub fn start_session(state: &AppState, user_id: i64) -> Result<HeaderValue, Response> {
    let secret = random_secret();
    let expires = db::now() + SESSION_DAYS * 86400;
    state.db.create_session(&hash_secret(&secret), user_id, &random_secret(), expires).map_err(|e| {
        error!("creating a session failed: {e}");
        pages::message(state, None, StatusCode::INTERNAL_SERVER_ERROR, "Sign-in failed", "Please try again.")
    })?;
    Ok(cookie(state, SESSION_COOKIE, &secret, SESSION_DAYS * 86400))
}

/// Where to go after signing in: only a path on this site.
pub fn safe_next(next: Option<&str>) -> String {
    match next {
        Some(n)
            if n.starts_with('/') && !n.starts_with("//") && !n.contains('\\') && !n.chars().any(char::is_control) =>
        {
            n.to_string()
        }
        _ => "/account/".into(),
    }
}

/// Every form POST: the request must come from this site, and a signed-in form must carry the session's token.
pub fn check_form(state: &AppState, headers: &HeaderMap, viewer: Option<&Viewer>, csrf: &str) -> Result<(), Response> {
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
        && origin != state.urls.origin()
    {
        let message = format!(
            "This form was sent from {origin}, but this server's public_url is {}. Open the site at that address.",
            state.config.public_url
        );
        return Err(pages::message(state, viewer, StatusCode::FORBIDDEN, "Form refused", &message));
    }
    if let Some(v) = viewer
        && !constant_time_eq(v.csrf.as_bytes(), csrf.as_bytes())
    {
        let message = "The form was out of date. Reload the page and try again.";
        return Err(pages::message(state, Some(v), StatusCode::FORBIDDEN, "Form refused", message));
    }
    Ok(())
}

/// Redirects to the sign-in page when nobody is signed in.
pub fn require(state: &AppState, viewer: Option<Viewer>, here: &str) -> Result<Viewer, Response> {
    viewer.ok_or_else(|| {
        if state.config.sign_in_enabled() {
            let query = serde_urlencoded::to_string([("next", here)]).unwrap_or_default();
            see_other(state, &format!("/signin/?{query}"), Vec::new())
        } else {
            pages::not_found(state, None, "Accounts are not enabled on this server.")
        }
    })
}

/// The client's address, for rate limits. Behind a proxy it is the last `X-Forwarded-For` entry,
/// the one the proxy itself added; entries before it come from the client and can be forged.
pub struct ClientIp(pub String);

impl FromRequestParts<Arc<AppState>> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &Arc<AppState>) -> Result<Self, Self::Rejection> {
        if state.config.behind_proxy
            && let Some(ip) = parts
                .headers
                .get_all("x-forwarded-for")
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(','))
                .map(str::trim)
                .rfind(|s| !s.is_empty())
        {
            return Ok(ClientIp(ip.to_string()));
        }
        let ip = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip().to_string());
        Ok(ClientIp(ip.unwrap_or_else(|| "unknown".into())))
    }
}

/// Counts events per key over a sliding 15-minute window.
#[derive(Default)]
pub struct RateLimiter {
    events: Mutex<HashMap<String, Vec<i64>>>,
}

impl RateLimiter {
    pub fn count(&self, key: &str) -> usize {
        let cutoff = db::now() - RATE_WINDOW_SECS;
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        events.retain(|_, times| {
            times.retain(|&t| t > cutoff);
            !times.is_empty()
        });
        events.get(key).map_or(0, Vec::len)
    }

    pub fn record(&self, key: &str) {
        self.events.lock().unwrap_or_else(|e| e.into_inner()).entry(key.to_string()).or_default().push(db::now());
    }

    pub fn clear(&self, key: &str) {
        self.events.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Steam,
    Discord,
    Github,
}

impl Provider {
    pub const ALL: [Provider; 3] = [Provider::Steam, Provider::Discord, Provider::Github];

    fn parse(s: &str) -> Option<Provider> {
        Provider::ALL.into_iter().find(|p| p.as_str() == s)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Steam => "steam",
            Provider::Discord => "discord",
            Provider::Github => "github",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Provider::Steam => "Steam",
            Provider::Discord => "Discord",
            Provider::Github => "GitHub",
        }
    }

    pub fn enabled(self, state: &AppState) -> bool {
        let auth = &state.config.auth;
        match self {
            Provider::Steam => auth.steam.is_some(),
            Provider::Discord => auth.discord.is_some(),
            Provider::Github => auth.github.is_some(),
        }
    }

    /// The provider an identity key belongs to, for labels.
    pub fn of_key(key: &str) -> &'static str {
        match key.split_once(':').map(|(p, _)| p) {
            Some("steam") => "Steam",
            Some("discord") => "Discord",
            Some("github") => "GitHub",
            _ => "Email",
        }
    }
}

/// Where each provider is reached; tests point these at a local stand-in.
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub steam_login: String,
    pub steam_api: String,
    pub discord: oauth::OAuthEndpoints,
    pub github: oauth::OAuthEndpoints,
    /// GitHub's REST API, where Strata's latest release is looked up.
    pub github_api: String,
    /// Where game art comes from.
    pub steam_cdn: String,
    /// Where art lives under the hashed paths Steam's store API names.
    pub steam_store_assets: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Endpoints {
            steam_login: "https://steamcommunity.com/openid/login".into(),
            steam_api: "https://api.steampowered.com".into(),
            discord: oauth::OAuthEndpoints {
                authorize: "https://discord.com/oauth2/authorize".into(),
                token: "https://discord.com/api/oauth2/token".into(),
                user: "https://discord.com/api/users/@me".into(),
            },
            github: oauth::OAuthEndpoints {
                authorize: "https://github.com/login/oauth/authorize".into(),
                token: "https://github.com/login/oauth/access_token".into(),
                user: "https://api.github.com/user".into(),
            },
            github_api: "https://api.github.com".into(),
            steam_cdn: "https://cdn.cloudflare.steamstatic.com".into(),
            steam_store_assets: "https://shared.akamai.steamstatic.com/store_item_assets".into(),
        }
    }
}

/// A sign-in that left for the provider and has not come back yet.
pub struct AuthStart {
    provider: Provider,
    link_user: Option<i64>,
    invite: Option<String>,
    next: String,
    created: i64,
}

#[derive(Deserialize, Default)]
struct StartQuery {
    next: Option<String>,
    invite: Option<String>,
    #[serde(default)]
    link: bool,
}

async fn start(
    State(state): State<Arc<AppState>>,
    Path(provider): Path<String>,
    MaybeViewer(viewer): MaybeViewer,
    query: Result<Query<StartQuery>, QueryRejection>,
) -> Response {
    let Some(provider) = Provider::parse(&provider).filter(|p| p.enabled(&state)) else {
        return pages::not_found(&state, viewer.as_ref(), "That sign-in method is not enabled on this server.");
    };
    let Query(query) = query.unwrap_or_default();
    let link_user = match (query.link, &viewer) {
        (false, _) => None,
        (true, Some(v)) => Some(v.user.id),
        (true, None) => return see_other(&state, "/signin/?next=/account/", Vec::new()),
    };
    let state_value = random_secret();
    {
        let mut starts = state.auth_starts.lock().unwrap_or_else(|e| e.into_inner());
        let cutoff = db::now() - AUTH_START_SECS;
        starts.retain(|_, s| s.created > cutoff);
        starts.insert(
            state_value.clone(),
            AuthStart {
                provider,
                link_user,
                invite: query.invite.filter(|i| !i.is_empty()),
                next: safe_next(query.next.as_deref()),
                created: db::now(),
            },
        );
    }
    let location = match provider {
        Provider::Steam => steam::login_url(&state, &state_value),
        Provider::Discord | Provider::Github => oauth::authorize_url(&state, provider, &state_value),
    };
    redirect(&location, vec![cookie(&state, AUTH_COOKIE, &state_value, AUTH_START_SECS)])
}

async fn callback(
    State(state): State<Arc<AppState>>,
    Path(provider): Path<String>,
    MaybeViewer(viewer): MaybeViewer,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let Some(provider) = Provider::parse(&provider).filter(|p| p.enabled(&state)) else {
        return pages::not_found(&state, viewer.as_ref(), "That sign-in method is not enabled on this server.");
    };
    let params: Vec<(String, String)> =
        serde_urlencoded::from_str(query.as_deref().unwrap_or_default()).unwrap_or_default();
    let param = |name: &str| params.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    let clear = cookie(&state, AUTH_COOKIE, "", 0);
    let fail = |message: &str| {
        let mut res = pages::message(&state, viewer.as_ref(), StatusCode::BAD_REQUEST, "Sign-in failed", message);
        res.headers_mut().append(header::SET_COOKIE, clear.clone());
        res
    };

    // The cookie ties the callback to the browser that started it, so nobody can sign someone else into
    // their own account by sending them a callback link.
    let cookie_state = read_cookie(&headers, AUTH_COOKIE).unwrap_or_default();
    let query_state = param("state").unwrap_or_default();
    if cookie_state.is_empty() || !constant_time_eq(cookie_state.as_bytes(), query_state.as_bytes()) {
        return fail("The sign-in could not be matched to this browser, or it took too long. Please start again.");
    }
    let start = state.auth_starts.lock().unwrap_or_else(|e| e.into_inner()).remove(&cookie_state);
    let Some(start) = start.filter(|s| s.provider == provider && s.created > db::now() - AUTH_START_SECS) else {
        return fail("The sign-in took too long. Please start again.");
    };
    if param("error").is_some() {
        return fail(&format!("{} sign-in was cancelled.", provider.label()));
    }
    let verified = match provider {
        Provider::Steam => steam::verify(&state, &params, &cookie_state).await,
        Provider::Discord | Provider::Github => oauth::verify(&state, provider, &params).await,
    };
    let (key, display) = match verified {
        Ok(found) => found,
        Err(message) => return fail(&message),
    };
    let mut res = complete(&state, viewer.as_ref(), start, &key, &display);
    res.headers_mut().append(header::SET_COOKIE, clear);
    res
}

/// After a provider vouched for `key`: link it, sign in with it, or create an account for it.
fn complete(state: &AppState, viewer: Option<&Viewer>, start: AuthStart, key: &str, display: &str) -> Response {
    let error = |status: StatusCode, message: &str| pages::message(state, viewer, status, "Sign-in failed", message);
    let internal = |e: &dyn std::fmt::Display| {
        error!("sign-in for {key}: {e}");
        error(StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong. Please try again.")
    };
    let label = start.provider.label();

    if let Some(user_id) = start.link_user {
        if viewer.is_none_or(|v| v.user.id != user_id) {
            return error(StatusCode::FORBIDDEN, "Sign in again before linking another sign-in method.");
        }
        return match state.db.identity(key) {
            Ok(Some(existing)) if existing.user_id == user_id => see_other(state, "/account/?n=linked", Vec::new()),
            Ok(Some(_)) => {
                error(StatusCode::CONFLICT, &format!("That {label} account is linked to another account here."))
            }
            Ok(None) => match state.db.add_identity(user_id, key, display) {
                Ok(()) => {
                    info!(key, "linked to user {user_id}");
                    see_other(state, "/account/?n=linked", Vec::new())
                }
                Err(e) => internal(&e),
            },
            Err(e) => internal(&e),
        };
    }

    let user = match state.db.identity(key) {
        Err(e) => return internal(&e),
        Ok(Some(identity)) => {
            if identity.display != display {
                let _ = state.db.set_display(key, display);
            }
            match state.db.user(identity.user_id) {
                Ok(Some(user)) => user,
                Ok(None) => return error(StatusCode::NOT_FOUND, "That account no longer exists."),
                Err(e) => return internal(&e),
            }
        }
        Ok(None) => {
            let admin = state.config.admins.iter().any(|a| a == key);
            let invite_hash = start.invite.as_deref().map(hash_secret);
            let invited = match &invite_hash {
                Some(hash) => match state.db.invite_open(hash) {
                    Ok(open) => open,
                    Err(e) => return internal(&e),
                },
                None => false,
            };
            if start.invite.is_some() && !invited {
                return error(StatusCode::GONE, "That invite has been used or has expired.");
            }
            if state.config.signups == Signups::Invite && !admin && !invited {
                return error(StatusCode::FORBIDDEN, "This server is invite only. Ask an admin for an invite link.");
            }
            let username = clean_username(display, start.provider.as_str());
            let account = NewAccount {
                username: &username,
                state: if admin || invited { UserState::Active } else { UserState::Pending },
                key,
                display,
                password_hash: None,
                invite_hash: invite_hash.as_deref().filter(|_| invited),
            };
            match state.db.create_account(&account) {
                Ok(user) => {
                    info!(key, username = %user.username, state = user.state.as_str(), "account created");
                    user
                }
                Err(CreateError::InviteGone) => {
                    return error(StatusCode::GONE, "That invite has been used or has expired.");
                }
                Err(CreateError::IdentityTaken) => return error(StatusCode::CONFLICT, "Please sign in again."),
                Err(CreateError::Db(e)) => return internal(&e),
            }
        }
    };
    if effective_state(state, &user) == UserState::Disabled {
        return error(StatusCode::FORBIDDEN, "This account is disabled.");
    }
    let session = match start_session(state, user.id) {
        Ok(cookie) => cookie,
        Err(res) => return res,
    };
    info!(key, username = %user.username, "signed in with {label}");
    see_other(state, &start.next, vec![session])
}

/// A username from a provider's display name: letters, digits and `_`, 3 to 32 characters.
pub fn clean_username(display: &str, fallback: &str) -> String {
    let mut name = String::new();
    for c in display.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c);
        } else if !name.ends_with('_') && !name.is_empty() {
            name.push('_');
        }
    }
    let name: String = name.trim_end_matches('_').chars().take(32).collect();
    if name.len() >= 3 { name } else { format!("{fallback}_user") }
}

pub fn is_username(s: &str) -> bool {
    (3..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[derive(Deserialize, Default)]
pub struct SigninQuery {
    next: Option<String>,
    invite: Option<String>,
}

async fn signin_page(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    query: Result<Query<SigninQuery>, QueryRejection>,
) -> Response {
    let Query(query) = query.unwrap_or_default();
    if viewer.is_some() {
        return see_other(&state, &safe_next(query.next.as_deref()), Vec::new());
    }
    signin_form(&state, query.next.as_deref(), query.invite.as_deref(), None, "", StatusCode::OK)
}

/// The sign-in choices: each enabled provider, and the password form.
pub fn signin_form(
    state: &AppState,
    next: Option<&str>,
    invite: Option<&str>,
    error: Option<&str>,
    email: &str,
    status: StatusCode,
) -> Response {
    if !state.config.sign_in_enabled() {
        return pages::not_found(state, None, "Accounts are not enabled on this server.");
    }
    let next = safe_next(next);
    let with = |path: &str| {
        let mut params = vec![("next", next.as_str())];
        if let Some(i) = invite {
            params.push(("invite", i));
        }
        state.urls.path(&format!("{path}?{}", serde_urlencoded::to_string(params).unwrap_or_default()))
    };
    let body = html! {
        h1 { "Sign in" }
        @if invite.is_some() { p.notice { "You have an invite. Sign in with any of these to create your account." } }
        @if let Some(e) = error { p.error { (e) } }
        div.signin {
            @for p in Provider::ALL {
                @if p.enabled(state) {
                    a.button.provider href=(with(&format!("/auth/{}/", p.as_str()))) { "Sign in with " (p.label()) }
                }
            }
        }
        @if state.config.auth.password.is_some() {
            form.stack method="post" action=(state.urls.path("/signin/")) {
                input type="hidden" name="next" value=(next);
                label { "Email" input type="email" name="email" value=(email) required autocomplete="email"; }
                label { "Password" input type="password" name="password" required autocomplete="current-password"; }
                button type="submit" { "Sign in" }
            }
            p {
                a href=(with("/signup/")) { "Create an account" } " · "
                a href=(state.urls.path("/forgot/")) { "Forgot your password?" }
            }
        }
    };
    let mut res = pages::private_page(state, None, "Sign in", body);
    *res.status_mut() = status;
    res
}

async fn invite_page(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path(code): Path<String>,
) -> Response {
    if let Some(v) = &viewer {
        return pages::message(
            &state,
            Some(v),
            StatusCode::OK,
            "Invite",
            "You are signed in already, so this invite is not needed.",
        );
    }
    match state.db.invite_open(&hash_secret(&code)) {
        Ok(true) => signin_form(&state, None, Some(&code), None, "", StatusCode::OK),
        Ok(false) => {
            pages::message(&state, None, StatusCode::GONE, "Invite", "This invite has been used or has expired.")
        }
        Err(e) => {
            error!("reading an invite failed: {e}");
            pages::message(&state, None, StatusCode::INTERNAL_SERVER_ERROR, "Invite", "Please try again.")
        }
    }
}

#[derive(Deserialize)]
struct CsrfForm {
    #[serde(default)]
    csrf: String,
}

async fn signout(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    headers: HeaderMap,
    Form(form): Form<CsrfForm>,
) -> Response {
    if let Some(v) = &viewer {
        if let Err(res) = check_form(&state, &headers, Some(v), &form.csrf) {
            return res;
        }
        if let Err(e) = state.db.delete_session(&v.session_hash) {
            warn!("deleting a session failed: {e}");
        }
    }
    see_other(&state, "/", vec![cookie(&state, SESSION_COOKIE, "", 0)])
}

/// The hidden field every signed-in form carries.
pub fn csrf_field(viewer: &Viewer) -> Markup {
    html! { input type="hidden" name="csrf" value=(viewer.csrf); }
}

pub fn sign_out_others(state: &AppState, viewer: &Viewer) {
    if let Err(e) = state.db.delete_sessions(viewer.user.id, Some(&viewer.session_hash)) {
        warn!("signing out other sessions failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usernames_from_display_names() {
        assert_eq!(clean_username("Cool Modder!", "steam"), "Cool_Modder");
        assert_eq!(clean_username("  ", "github"), "github_user");
        assert_eq!(clean_username("Ünïcode Ñame", "discord"), "n_code_ame");
        assert_eq!(clean_username(&"x".repeat(50), "steam").len(), 32);
        assert!(is_username("Alice_1") && !is_username("al") && !is_username("al ice"));
    }

    #[test]
    fn next_stays_on_this_site() {
        assert_eq!(safe_next(Some("/c/valheim/upload/")), "/c/valheim/upload/");
        for bad in ["//evil.example", "https://evil.example", "/\\evil", "evil", "/x\r\nSet-Cookie: a=b"] {
            assert_eq!(safe_next(Some(bad)), "/account/", "{bad}");
        }
    }
}
