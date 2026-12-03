//! The account page (username, sign-in methods, email and password, teams, API tokens) and team pages.

use std::collections::HashSet;
use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use maud::{Markup, html};
use serde::Deserialize;
use tracing::{error, info};

use crate::auth::{
    MaybeViewer, Provider, Viewer, check_form, csrf_field, hash_secret, is_username, random_secret, require, see_other,
};
use crate::db::{Role, TokenScope, is_unique_violation};
use crate::manifest::is_name;
use crate::pages;
use crate::publish::TOKEN_PREFIX;
use crate::server::AppState;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/account/", get(account))
        .route("/account/username", post(rename))
        .route("/account/unlink", post(unlink))
        .route("/account/tokens", post(create_token))
        .route("/account/tokens/{id}/revoke", post(revoke_token))
        .route("/teams", post(create_team))
        .route("/teams/{name}/", get(team_page))
        .route("/teams/{name}/members", post(set_member))
        .route("/teams/{name}/members/{user_id}/remove", post(remove_member))
        .route("/teams/{name}/delete", post(delete_team))
}

#[derive(Deserialize, Default)]
pub struct NoticeQuery {
    pub n: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CsrfOnly {
    csrf: String,
}

pub fn date(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0).map_or_else(String::new, |d| d.format("%Y-%m-%d %H:%M UTC").to_string())
}

fn account_notice(code: &str) -> Option<(&'static str, bool)> {
    Some(match code {
        "linked" => ("Sign-in method linked.", false),
        "unlinked" => ("Sign-in method removed.", false),
        "last-identity" => ("That is your only way to sign in, so it stays.", true),
        "renamed" => ("Username changed.", false),
        "bad-name" => ("Usernames are 3 to 32 letters, digits or _.", true),
        "name-taken" => ("That username is taken.", true),
        "password-changed" => ("Password changed. Your other devices have been signed out.", false),
        "wrong-password" => ("That password is not right.", true),
        "bad-password" => ("Passwords must be 10 to 256 characters long.", true),
        "no-password" => ("This account has no email sign-in.", true),
        "email-sent" => ("We sent a link to the new address. The change takes effect when you open it.", false),
        "bad-email" => ("Enter a valid email address.", true),
        "email-taken" => ("Another account uses that address.", true),
        "too-many" => ("Too many emails were requested. Please wait 15 minutes and try again.", true),
        "token-revoked" => ("Token revoked.", false),
        "bad-token-name" => ("Give the token a name of 1 to 64 characters.", true),
        "bad-team" => ("Team names are 1 to 64 letters, digits or _.", true),
        "team-taken" => ("A team with that name exists already.", true),
        "team-reserved" => {
            ("Packages on this server already use that owner name. Ask an admin to give you that team.", true)
        }
        "team-deleted" => ("Team deleted.", false),
        "left-team" => ("You left the team.", false),
        _ => return None,
    })
}

fn signed_in(state: &AppState, viewer: Option<Viewer>, here: &str) -> Result<Viewer, Response> {
    require(state, viewer, here)
}

async fn account(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    query: Result<Query<NoticeQuery>, QueryRejection>,
) -> Response {
    let viewer = match signed_in(&state, viewer, "/account/") {
        Ok(v) => v,
        Err(res) => return res,
    };
    let notice = query.ok().and_then(|Query(q)| q.n).and_then(|n| account_notice(&n));
    let (identities, tokens) = match (state.db.identities(viewer.user.id), state.db.tokens(viewer.user.id)) {
        (Ok(i), Ok(t)) => (i, t),
        (Err(e), _) | (_, Err(e)) => {
            error!("reading the account failed: {e}");
            return pages::message(
                &state,
                Some(&viewer),
                StatusCode::INTERNAL_SERVER_ERROR,
                "Account",
                "Please try again.",
            );
        }
    };
    let email = identities.iter().find(|i| i.email().is_some());
    let unlinked: Vec<Provider> = Provider::ALL
        .into_iter()
        .filter(|p| p.enabled(&state) && !identities.iter().any(|i| i.key.starts_with(&format!("{}:", p.as_str()))))
        .collect();
    let path = |p: &str| state.urls.path(p);
    let csrf = csrf_field(&viewer);

    let body = html! {
        h1 { "Your account" }
        (pages::notice(notice))
        @if !viewer.active() {
            p.notice { "Your account is waiting for an admin's approval. Until then you cannot create teams or upload." }
        }
        section.panel {
            h2 { "Username" }
            form.row method="post" action=(path("/account/username")) {
                (csrf)
                input name="username" value=(viewer.user.username) required minlength="3" maxlength="32" pattern="[A-Za-z0-9_]+" aria-label="Username";
                button type="submit" { "Rename" }
            }
            @if viewer.is_admin { p.muted { "You are an admin." } }
        }
        section.panel {
            h2 { "Sign-in methods" }
            table {
                thead { tr { th { "Method" } th { "Account" } th { "Id" } th {} } }
                tbody {
                    @for i in &identities {
                        tr {
                            td { (Provider::of_key(&i.key)) }
                            td { (i.display) @if i.email().is_some() && i.verified.is_none() { " " span.tag.warn { "not confirmed" } } }
                            td { code { (i.key) } }
                            td {
                                @if identities.len() > 1 {
                                    form.inline method="post" action=(path("/account/unlink")) {
                                        (csrf)
                                        input type="hidden" name="key" value=(i.key);
                                        button.link type="submit" { "Remove" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            @if !unlinked.is_empty() {
                p {
                    @for p in &unlinked {
                        a.button.secondary href=(path(&format!("/auth/{}/?link=true", p.as_str()))) { "Link " (p.label()) } " "
                    }
                }
            }
            p.muted { "An admin can make an account an admin by adding one of these ids to the server's config." }
        }
        @if let Some(email) = email {
            section.panel {
                h2 { "Email and password" }
                p { "Email: " strong { (email.display) } }
                form.stack method="post" action=(path("/account/email")) {
                    (csrf)
                    label { "New email address" input type="email" name="email" required autocomplete="email"; }
                    label { "Current password" input type="password" name="password" required autocomplete="current-password"; }
                    button type="submit" { "Change email" }
                }
                form.stack method="post" action=(path("/account/password")) {
                    (csrf)
                    label { "Current password" input type="password" name="current" required autocomplete="current-password"; }
                    label { "New password " span.muted { "(10 characters or more)" } input type="password" name="password" required minlength="10" maxlength="256" autocomplete="new-password"; }
                    button type="submit" { "Change password" }
                }
            }
        }
        @if viewer.active() {
            section.panel id="teams" {
                h2 { "Teams" }
                p.muted { "A team's name is the owner in " code { "Owner-Name-1.2.3" } ". Its members can upload packages under it." }
                @if viewer.teams.is_empty() {
                    p { "You are not in a team yet." }
                } @else {
                    ul {
                        @for (team, role) in &viewer.teams {
                            li { a href=(path(&format!("/teams/{}/", team.name))) { (team.name) } " " span.muted { "(" (role.as_str()) ")" } }
                        }
                    }
                }
                form.row method="post" action=(path("/teams")) {
                    (csrf)
                    input name="name" required maxlength="64" pattern="[A-Za-z0-9_]+" placeholder="TeamName" aria-label="Team name";
                    button type="submit" { "Create team" }
                }
            }
            section.panel {
                h2 { "API tokens" }
                p.muted {
                    "A token publishes for your teams from a script or CI, with " code { "Authorization: Bearer <token>" } ". "
                    (pages::docs_link(&state, "#publishing", "How to publish"))
                }
                @if !tokens.is_empty() {
                    table {
                        thead { tr { th { "Name" } th { "May publish" } th { "Created" } th { "Last used" } th {} } }
                        tbody {
                            @for t in &tokens {
                                tr {
                                    td { (t.name) }
                                    td { @if t.scope == TokenScope::Modpacks { "Modpacks" } @else { "Packages and modpacks" } }
                                    td { (date(t.created)) }
                                    td { (t.last_used.map(date).unwrap_or_else(|| "never".into())) }
                                    td {
                                        form.inline method="post" action=(path(&format!("/account/tokens/{}/revoke", t.id))) {
                                            (csrf)
                                            button.link type="submit" { "Revoke" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                form.row method="post" action=(path("/account/tokens")) {
                    (csrf)
                    input name="name" required maxlength="64" placeholder="my-ci" aria-label="Token name";
                    button type="submit" { "Create token" }
                }
            }
        }
    };
    pages::private_page(&state, Some(&viewer), "Your account", body)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RenameForm {
    csrf: String,
    username: String,
}

async fn rename(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    headers: HeaderMap,
    Form(form): Form<RenameForm>,
) -> Response {
    let viewer = match signed_in(&state, viewer, "/account/") {
        Ok(v) => v,
        Err(res) => return res,
    };
    if let Err(res) = check_form(&state, &headers, Some(&viewer), &form.csrf) {
        return res;
    }
    if !is_username(&form.username) {
        return see_other(&state, "/account/?n=bad-name", Vec::new());
    }
    match state.db.rename(viewer.user.id, &form.username) {
        Ok(()) => see_other(&state, "/account/?n=renamed", Vec::new()),
        Err(e) if is_unique_violation(&e) => see_other(&state, "/account/?n=name-taken", Vec::new()),
        Err(e) => internal(&state, &viewer, &e),
    }
}

fn internal(state: &AppState, viewer: &Viewer, e: &dyn std::fmt::Display) -> Response {
    error!("{e}");
    pages::message(state, Some(viewer), StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong", "Please try again.")
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UnlinkForm {
    csrf: String,
    key: String,
}

async fn unlink(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    headers: HeaderMap,
    Form(form): Form<UnlinkForm>,
) -> Response {
    let viewer = match signed_in(&state, viewer, "/account/") {
        Ok(v) => v,
        Err(res) => return res,
    };
    if let Err(res) = check_form(&state, &headers, Some(&viewer), &form.csrf) {
        return res;
    }
    match state.db.unlink_identity(viewer.user.id, &form.key) {
        Ok(true) => see_other(&state, "/account/?n=unlinked", Vec::new()),
        Ok(false) => see_other(&state, "/account/?n=last-identity", Vec::new()),
        Err(e) => internal(&state, &viewer, &e),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct NameForm {
    csrf: String,
    name: String,
}

fn approved(state: &AppState, viewer: &Viewer) -> Result<(), Response> {
    if viewer.active() {
        return Ok(());
    }
    let message = "Your account is waiting for an admin's approval.";
    Err(pages::message(state, Some(viewer), StatusCode::FORBIDDEN, "Not yet", message))
}

async fn create_token(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    headers: HeaderMap,
    Form(form): Form<NameForm>,
) -> Response {
    let viewer = match signed_in(&state, viewer, "/account/") {
        Ok(v) => v,
        Err(res) => return res,
    };
    if let Err(res) = check_form(&state, &headers, Some(&viewer), &form.csrf).and_then(|()| approved(&state, &viewer)) {
        return res;
    }
    let name = form.name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return see_other(&state, "/account/?n=bad-token-name", Vec::new());
    }
    let token = format!("{TOKEN_PREFIX}{}", random_secret());
    if let Err(e) = state.db.create_token(viewer.user.id, &hash_secret(&token), name) {
        return internal(&state, &viewer, &e);
    }
    info!(username = %viewer.user.username, "API token {name:?} created");
    let team = viewer.team_names().into_iter().next().unwrap_or_else(|| "MyTeam".into());
    let example = format!(
        "curl -X POST \"{}?owner={team}\" \\\n  -H \"Authorization: Bearer {token}\" \\\n  --data-binary @MyMod.zip",
        state.urls.packages_api("<community>")
    );
    let body = html! {
        h1 { "API token created" }
        p { "Copy the token now. It is not shown again; if you lose it, revoke it and create another." }
        pre.token { code { (token) } }
        p { "Publish with it like this:" }
        pre { code { (example) } }
        p { a href=(state.urls.path("/account/")) { "Back to your account" } }
    };
    pages::private_page(&state, Some(&viewer), "API token created", body)
}

async fn revoke_token(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnly>,
) -> Response {
    let viewer = match signed_in(&state, viewer, "/account/") {
        Ok(v) => v,
        Err(res) => return res,
    };
    if let Err(res) = check_form(&state, &headers, Some(&viewer), &form.csrf) {
        return res;
    }
    match state.db.delete_token(viewer.user.id, id) {
        Ok(_) => see_other(&state, "/account/?n=token-revoked", Vec::new()),
        Err(e) => internal(&state, &viewer, &e),
    }
}

/// Owner names already used by packages or by the config's `publishers`, in lower case. A team with one of these
/// names would take over those packages, so only an admin may create it.
pub fn claimed_owners(state: &AppState) -> HashSet<String> {
    let index = state.index();
    let packages = index.communities.iter().flat_map(|c| c.packages.iter().map(|p| p.owner.to_lowercase()));
    let publishers =
        state.config.publishers.iter().flat_map(|p| p.owners.iter()).filter(|o| *o != "*").map(|o| o.to_lowercase());
    let modpacks = state.db.modpack_owners().unwrap_or_else(|e| {
        error!("reading modpack owners failed: {e}");
        Vec::new()
    });
    packages.chain(publishers).chain(modpacks).collect()
}

pub fn is_team_name(name: &str) -> bool {
    name.len() <= 64 && is_name(name)
}

async fn create_team(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    headers: HeaderMap,
    Form(form): Form<NameForm>,
) -> Response {
    let viewer = match signed_in(&state, viewer, "/account/") {
        Ok(v) => v,
        Err(res) => return res,
    };
    if let Err(res) = check_form(&state, &headers, Some(&viewer), &form.csrf).and_then(|()| approved(&state, &viewer)) {
        return res;
    }
    let name = form.name.trim();
    if !is_team_name(name) {
        return see_other(&state, "/account/?n=bad-team#teams", Vec::new());
    }
    if claimed_owners(&state).contains(&name.to_lowercase()) {
        return see_other(&state, "/account/?n=team-reserved#teams", Vec::new());
    }
    match state.db.create_team(name, viewer.user.id) {
        Ok(team) => {
            info!(username = %viewer.user.username, "team {} created", team.name);
            see_other(&state, &format!("/teams/{}/", team.name), Vec::new())
        }
        Err(e) if is_unique_violation(&e) => see_other(&state, "/account/?n=team-taken#teams", Vec::new()),
        Err(e) => internal(&state, &viewer, &e),
    }
}

fn team_notice(code: &str) -> Option<(&'static str, bool)> {
    Some(match code {
        "added" => ("Member saved.", false),
        "removed" => ("Member removed.", false),
        "no-user" => ("There is no user with that name.", true),
        "last-owner" => ("A team needs at least one owner.", true),
        "has-packages" => ("The team still has packages or modpacks, so only an admin can delete it.", true),
        _ => return None,
    })
}

/// The team's packages in every community, as (community id, owner, name).
fn team_packages(state: &AppState, team: &str) -> Vec<(String, String, String)> {
    let index = state.index();
    index
        .communities
        .iter()
        .flat_map(|c| {
            c.packages.iter().filter(|p| p.owner == team).map(|p| (c.id.clone(), p.owner.clone(), p.name.clone()))
        })
        .collect()
}

async fn team_page(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path(name): Path<String>,
    query: Result<Query<NoticeQuery>, QueryRejection>,
) -> Response {
    let team = match state.db.team_by_name(&name) {
        Ok(Some(team)) => team,
        Ok(None) => return pages::not_found(&state, viewer.as_ref(), &format!("There is no team {name}.")),
        Err(e) => {
            error!("reading a team failed: {e}");
            return pages::message(
                &state,
                viewer.as_ref(),
                StatusCode::INTERNAL_SERVER_ERROR,
                "Team",
                "Please try again.",
            );
        }
    };
    let members = state.db.members(team.id).unwrap_or_default();
    let packages = team_packages(&state, &team.name);
    let modpacks = state.db.modpacks_of(&team.name).unwrap_or_default();
    let notice = query.ok().and_then(|Query(q)| q.n).and_then(|n| team_notice(&n));
    let manage = viewer.as_ref().filter(|v| v.owns(&team.name) || v.is_admin);
    let path = |p: &str| state.urls.path(&format!("/teams/{}/{p}", team.name));
    let role_select = |selected: Role| -> Markup {
        html! {
            select name="role" aria-label="Role" {
                @for r in [Role::Member, Role::Owner] { option value=(r.as_str()) selected[r == selected] { (r.as_str()) } }
            }
        }
    };

    let body = html! {
        h1 { (team.name) }
        (pages::notice(notice))
        section.panel {
            h2 { "Members" }
            table {
                thead { tr { th { "User" } th { "Role" } th {} } }
                tbody {
                    @for m in &members {
                        tr {
                            td { (m.username) }
                            td {
                                @if let Some(v) = manage {
                                    form.inline method="post" action=(path("members")) {
                                        (csrf_field(v))
                                        input type="hidden" name="username" value=(m.username);
                                        (role_select(m.role))
                                        button.link type="submit" { "Save" }
                                    }
                                } @else { (m.role.as_str()) }
                            }
                            td {
                                @if let Some(v) = manage.or(viewer.as_ref().filter(|v| v.user.id == m.user_id)) {
                                    form.inline method="post" action=(path(&format!("members/{}/remove", m.user_id))) {
                                        (csrf_field(v))
                                        button.link type="submit" { @if v.user.id == m.user_id { "Leave" } @else { "Remove" } }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            @if let Some(v) = manage {
                form.row method="post" action=(path("members")) {
                    (csrf_field(v))
                    input name="username" required placeholder="username" aria-label="Username";
                    (role_select(Role::Member))
                    button type="submit" { "Add member" }
                }
            }
        }
        section.panel {
            h2 { "Packages" }
            @if packages.is_empty() {
                p.muted { "No packages yet." }
            } @else {
                ul {
                    @for (c, o, n) in &packages {
                        li { a href=(state.urls.package_page(c, o, n)) { (o) "-" (n) } " " span.muted { "in " (c) } }
                    }
                }
            }
        }
        section.panel {
            h2 { "Modpacks" }
            @if modpacks.is_empty() {
                p.muted { "No modpacks yet. Strata publishes a profile as a modpack under any team you are in." }
            } @else {
                ul {
                    @for m in &modpacks {
                        li {
                            a href=(state.urls.modpack_page(&m.community, &m.owner, &m.name)) { (m.owner) "/" (m.name) }
                            " " span.muted { "in " (m.community) ", revision " (m.latest) }
                        }
                    }
                }
            }
        }
        @if let Some(v) = manage {
            details.remove {
                summary { "Delete team" }
                form method="post" action=(path("delete")) {
                    (csrf_field(v))
                    p.muted { "Packages and modpacks stay on the server; only the team and its members list go." }
                    button.danger type="submit" { "Delete " (team.name) }
                }
            }
        }
    };
    pages::page(&state, viewer.as_ref(), &team.name, body)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MemberForm {
    csrf: String,
    username: String,
    role: String,
}

/// The signed-in viewer and the named team, once the form passed its checks; permissions are up to the caller.
fn managed(
    state: &AppState,
    viewer: Option<Viewer>,
    name: &str,
    headers: &HeaderMap,
    csrf: &str,
) -> Result<(Viewer, crate::db::Team), Response> {
    let viewer = signed_in(state, viewer, &format!("/teams/{name}/"))?;
    check_form(state, headers, Some(&viewer), csrf)?;
    let team = match state.db.team_by_name(name) {
        Ok(Some(team)) => team,
        Ok(None) => return Err(pages::not_found(state, Some(&viewer), &format!("There is no team {name}."))),
        Err(e) => return Err(internal(state, &viewer, &e)),
    };
    Ok((viewer, team))
}

async fn set_member(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path(name): Path<String>,
    headers: HeaderMap,
    Form(form): Form<MemberForm>,
) -> Response {
    let (viewer, team) = match managed(&state, viewer, &name, &headers, &form.csrf) {
        Ok(found) => found,
        Err(res) => return res,
    };
    if !(viewer.owns(&team.name) || viewer.is_admin) {
        return pages::message(
            &state,
            Some(&viewer),
            StatusCode::FORBIDDEN,
            "Team",
            "Only the team's owners can change its members.",
        );
    }
    let back = |n: &str| see_other(&state, &format!("/teams/{}/?n={n}", team.name), Vec::new());
    let role = Role::parse(&form.role).unwrap_or(Role::Member);
    let user = match state.db.user_by_name(form.username.trim()) {
        Ok(Some(user)) => user,
        Ok(None) => return back("no-user"),
        Err(e) => return internal(&state, &viewer, &e),
    };
    let members = state.db.members(team.id).unwrap_or_default();
    let owners = members.iter().filter(|m| m.role == Role::Owner).count();
    let demoting_last =
        members.iter().any(|m| m.user_id == user.id && m.role == Role::Owner) && role != Role::Owner && owners == 1;
    if demoting_last {
        return back("last-owner");
    }
    match state.db.set_member(team.id, user.id, role) {
        Ok(()) => back("added"),
        Err(e) => internal(&state, &viewer, &e),
    }
}

async fn remove_member(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path((name, user_id)): Path<(String, i64)>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnly>,
) -> Response {
    let (viewer, team) = match managed(&state, viewer, &name, &headers, &form.csrf) {
        Ok(found) => found,
        Err(res) => return res,
    };
    let leaving = viewer.user.id == user_id;
    if !(leaving || viewer.owns(&team.name) || viewer.is_admin) {
        return pages::message(
            &state,
            Some(&viewer),
            StatusCode::FORBIDDEN,
            "Team",
            "Only the team's owners can remove members.",
        );
    }
    let members = state.db.members(team.id).unwrap_or_default();
    let owners = members.iter().filter(|m| m.role == Role::Owner).count();
    if members.iter().any(|m| m.user_id == user_id && m.role == Role::Owner) && owners == 1 {
        return see_other(&state, &format!("/teams/{}/?n=last-owner", team.name), Vec::new());
    }
    if let Err(e) = state.db.remove_member(team.id, user_id) {
        return internal(&state, &viewer, &e);
    }
    if leaving {
        see_other(&state, "/account/?n=left-team#teams", Vec::new())
    } else {
        see_other(&state, &format!("/teams/{}/?n=removed", team.name), Vec::new())
    }
}

async fn delete_team(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path(name): Path<String>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnly>,
) -> Response {
    let (viewer, team) = match managed(&state, viewer, &name, &headers, &form.csrf) {
        Ok(found) => found,
        Err(res) => return res,
    };
    if !(viewer.owns(&team.name) || viewer.is_admin) {
        return pages::message(
            &state,
            Some(&viewer),
            StatusCode::FORBIDDEN,
            "Team",
            "Only the team's owners can delete it.",
        );
    }
    let has_modpacks = state.db.modpacks_of(&team.name).map(|m| !m.is_empty()).unwrap_or(true);
    if !viewer.is_admin && (has_modpacks || !team_packages(&state, &team.name).is_empty()) {
        return see_other(&state, &format!("/teams/{}/?n=has-packages", team.name), Vec::new());
    }
    if let Err(e) = state.db.delete_team(team.id) {
        return internal(&state, &viewer, &e);
    }
    info!(username = %viewer.user.username, "team {} deleted", team.name);
    see_other(&state, "/account/?n=team-deleted#teams", Vec::new())
}

#[cfg(test)]
mod tests {
    use crate::config::Publisher;
    use crate::db::{Role, UserState};
    use crate::testutil::*;

    async fn server() -> TestServer {
        TestServer::new(
            |c| {
                accounts_on(c);
                c.admins = vec![FIRST_ACCOUNT_KEY.into()];
                c.publishers = vec![Publisher {
                    name: "ci".into(),
                    token: "0123456789abcdef".into(),
                    owners: vec!["Studio".into()],
                }];
            },
            &[("valheim/Team-Old-1.0.0.zip", package_zip("Old", "1.0.0", &[]))],
        )
        .await
    }

    fn token_in(page: &str) -> String {
        let start = page.find("mh_").unwrap_or_else(|| panic!("no token in {page}"));
        page[start..start + 67].to_string()
    }

    #[tokio::test]
    async fn existing_owners_are_reserved_for_admins_to_hand_out() {
        let s = server().await;
        let admin = s.account("admin", UserState::Active);
        let me = s.account("me", UserState::Active);
        for taken in ["team", "STUDIO"] {
            let res = s.post_form("/teams", Some(&me), &[("name", taken)]).await;
            assert!(res.location().ends_with("n=team-reserved#teams"), "{taken}: {}", res.location());
        }
        let res = s.post_form("/teams", Some(&me), &[("name", "NewTeam")]).await;
        assert_eq!(res.location(), "http://modhost.test/teams/NewTeam/");
        let res = s.post_form("/teams", Some(&me), &[("name", "newteam")]).await;
        assert!(res.location().ends_with("n=team-taken#teams"), "names are unique ignoring case");

        let res = s.post_form("/admin/teams", Some(&admin), &[("name", "Team"), ("owner", "me")]).await;
        assert!(res.location().ends_with("n=team-created"), "{}", res.location());
        let teams: Vec<_> = s.state.db.teams_of(me.user_id).unwrap().into_iter().map(|(t, _)| t.name).collect();
        assert_eq!(teams, ["NewTeam", "Team"]);
        assert!(s.get_as("/teams/Team/", &me).await.text().contains("Team-Old"));

        let waiting = s.account("waiting", UserState::Pending);
        assert_eq!(s.post_form("/teams", Some(&waiting), &[("name", "Mine")]).await.status, 403);
        let forged = Session { user_id: me.user_id, cookie: me.cookie.clone(), csrf: "stale".into() };
        let forged = s.post_form("/teams", Some(&forged), &[("name", "Other")]).await;
        assert_eq!(forged.status, 403, "the session's CSRF token is required");
    }

    #[tokio::test]
    async fn a_team_keeps_an_owner() {
        let s = server().await;
        let owner = s.account("owner", UserState::Active);
        let bob = s.account("bob", UserState::Active);
        s.post_form("/teams", Some(&owner), &[("name", "Crew")]).await;

        let added = s.post_form("/teams/Crew/members", Some(&owner), &[("username", "bob"), ("role", "member")]).await;
        assert!(added.location().ends_with("n=added"));
        let nobody =
            s.post_form("/teams/Crew/members", Some(&owner), &[("username", "nobody"), ("role", "member")]).await;
        assert!(nobody.location().ends_with("n=no-user"));
        let by_member = s.post_form("/teams/Crew/members", Some(&bob), &[("username", "bob"), ("role", "owner")]).await;
        assert_eq!(by_member.status, 403);

        let leave = format!("/teams/Crew/members/{}/remove", owner.user_id);
        assert!(s.post_form(&leave, Some(&owner), &[]).await.location().ends_with("n=last-owner"));
        let demote =
            s.post_form("/teams/Crew/members", Some(&owner), &[("username", "owner"), ("role", "member")]).await;
        assert!(demote.location().ends_with("n=last-owner"));

        s.post_form("/teams/Crew/members", Some(&owner), &[("username", "bob"), ("role", "owner")]).await;
        assert!(s.post_form(&leave, Some(&owner), &[]).await.location().ends_with("n=left-team#teams"));
        let crew = s.state.db.team_by_name("Crew").unwrap().unwrap();
        let members = s.state.db.members(crew.id).unwrap();
        assert_eq!(members.len(), 1);
        assert_eq!((members[0].username.as_str(), members[0].role), ("bob", Role::Owner));

        assert!(s.post_form("/teams/Crew/delete", Some(&bob), &[]).await.location().ends_with("n=team-deleted#teams"));
        assert!(s.state.db.team_by_name("Crew").unwrap().is_none());
    }

    #[tokio::test]
    async fn tokens_publish_until_revoked() {
        let s = server().await;
        let _admin = s.account("admin", UserState::Active);
        let me = s.account("me", UserState::Active);
        s.post_form("/teams", Some(&me), &[("name", "Mine")]).await;
        let publishing_docs = format!("<a href=\"{}#publishing\">", crate::config::DOCS_URL);
        assert!(s.get_as("/account/", &me).await.text().contains(&publishing_docs));

        let page = s.post_form("/account/tokens", Some(&me), &[("name", "ci")]).await;
        assert_eq!(page.status, 200);
        let token = token_in(&page.text());
        let res = s.publish_with_token("valheim", &token, package_zip("Mod", "1.0.0", &[])).await;
        assert_eq!(res.status, 201, "{}", res.text());
        assert_eq!(res.json()["published"][0]["full_name"], "Mine-Mod-1.0.0");
        let listed = s.state.db.tokens(me.user_id).unwrap();
        assert!(listed[0].last_used.is_some());
        assert_eq!(s.state.db.recent_uploads(10).unwrap()[0].uploader, "me");

        let other_team = package_zip_with(&manifest_with("Mod", "1.0.0", serde_json::json!({"author": "Team"})), &[]);
        let res = s
            .send(
                axum::http::Request::post("/api/v2/communities/valheim/packages?owner=Team")
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::from(other_team))
                    .unwrap(),
            )
            .await;
        assert_eq!(res.status, 403, "{}", res.text());

        s.post_form(&format!("/account/tokens/{}/revoke", listed[0].id), Some(&me), &[]).await;
        let res = s.publish_with_token("valheim", &token, package_zip("Mod", "1.1.0", &[])).await;
        assert_eq!(res.status, 401);

        let page = s.post_form("/account/tokens", Some(&me), &[("name", "again")]).await;
        let token = token_in(&page.text());
        s.state.db.set_state(me.user_id, UserState::Disabled).unwrap();
        assert_eq!(s.publish_with_token("valheim", &token, package_zip("Mod", "1.1.0", &[])).await.status, 403);
        s.state.db.set_state(me.user_id, UserState::Pending).unwrap();
        assert_eq!(s.publish_with_token("valheim", &token, package_zip("Mod", "1.1.0", &[])).await.status, 403);

        let waiting = s.account("waiting", UserState::Pending);
        assert_eq!(s.post_form("/account/tokens", Some(&waiting), &[("name", "ci")]).await.status, 403);
        assert_eq!(
            s.publish_with_token("valheim", "0123456789abcdef", package_zip("Tool", "1.0.0", &[])).await.status,
            201,
            "config publishers still work"
        );
    }

    #[tokio::test]
    async fn the_last_sign_in_method_stays_and_usernames_are_unique() {
        let s = server().await;
        let me = s.account("me", UserState::Active);
        let _other = s.account("other", UserState::Active);
        let key = s.state.db.identities(me.user_id).unwrap()[0].key.clone();
        let res = s.post_form("/account/unlink", Some(&me), &[("key", &key)]).await;
        assert!(res.location().ends_with("n=last-identity"), "{}", res.location());

        assert!(
            s.post_form("/account/username", Some(&me), &[("username", "OTHER")])
                .await
                .location()
                .ends_with("n=name-taken")
        );
        assert!(
            s.post_form("/account/username", Some(&me), &[("username", "a b")])
                .await
                .location()
                .ends_with("n=bad-name")
        );
        assert!(
            s.post_form("/account/username", Some(&me), &[("username", "renamed")])
                .await
                .location()
                .ends_with("n=renamed")
        );
        assert!(s.get_as("/account/", &me).await.text().contains("renamed"));
    }
}
