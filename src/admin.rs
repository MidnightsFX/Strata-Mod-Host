//! The admin page (accounts, invites, teams, the upload log) and the package-page actions:
//! deprecating a package (its team or an admin) and removing a version (an admin).

use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use maud::html;
use serde::Deserialize;
use tracing::{error, info};

use crate::account::{NoticeQuery, date, is_team_name};
use crate::auth::{self, MaybeViewer, Provider, Viewer, check_form, csrf_field, hash_secret, random_secret, see_other};
use crate::db::{self, UserState, is_unique_violation};
use crate::metadata::{self, PackageMeta};
use crate::pages;
use crate::server::AppState;

const INVITE_DAYS: i64 = 7;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/admin/", get(admin_page))
        .route("/admin/users/{id}/{action}", post(user_action))
        .route("/admin/invites", post(create_invite))
        .route("/admin/invites/{id}/revoke", post(revoke_invite))
        .route("/admin/teams", post(create_team))
        .route("/admin/teams/{id}/delete", post(delete_team))
        .route("/c/{c}/p/{owner}/{name}/deprecate", post(deprecate))
        .route("/c/{c}/p/{owner}/{name}/{version}/remove", post(remove_version))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CsrfOnly {
    csrf: String,
}

/// The signed-in admin; anyone else sees the page as missing.
fn admin(state: &AppState, viewer: Option<Viewer>) -> Result<Viewer, Response> {
    match viewer {
        Some(v) if v.is_admin => Ok(v),
        other => Err(pages::not_found(state, other.as_ref(), "There is no page here.")),
    }
}

fn admin_form(state: &AppState, viewer: Option<Viewer>, headers: &HeaderMap, csrf: &str) -> Result<Viewer, Response> {
    let v = admin(state, viewer)?;
    check_form(state, headers, Some(&v), csrf)?;
    Ok(v)
}

fn internal(state: &AppState, viewer: &Viewer, e: &dyn std::fmt::Display) -> Response {
    error!("{e}");
    pages::message(state, Some(viewer), StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong", "Please try again.")
}

fn admin_notice(code: &str) -> Option<(&'static str, bool)> {
    Some(match code {
        "approved" => ("Account approved.", false),
        "disabled" => ("Account disabled and signed out everywhere; its API tokens were revoked.", false),
        "enabled" => ("Account enabled.", false),
        "invite-revoked" => ("Invite revoked.", false),
        "team-created" => ("Team created.", false),
        "team-deleted" => ("Team deleted.", false),
        "bad-team" => ("Team names are 1 to 64 letters, digits or _.", true),
        "team-taken" => ("A team with that name exists already.", true),
        "no-user" => ("There is no user with that name.", true),
        _ => return None,
    })
}

async fn admin_page(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    query: Result<Query<NoticeQuery>, QueryRejection>,
) -> Response {
    let viewer = match admin(&state, viewer) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let loaded = (|| {
        Ok::<_, rusqlite::Error>((
            state.db.users()?,
            state.db.invites()?,
            state.db.teams()?,
            state.db.recent_uploads(50)?,
        ))
    })();
    let (users, invites, teams, uploads) = match loaded {
        Ok(found) => found,
        Err(e) => return internal(&state, &viewer, &e),
    };
    let notice = query.ok().and_then(|Query(q)| q.n).and_then(|n| admin_notice(&n));
    let path = |p: &str| state.urls.path(p);
    let csrf = csrf_field(&viewer);
    let now = db::now();

    let body = html! {
        h1 { "Admin" }
        (pages::notice(notice))
        p.muted {
            "New accounts: "
            @match state.config.signups {
                crate::config::Signups::Approval => "anyone can sign up, and waits for approval here.",
                crate::config::Signups::Invite => "only an invite link creates an account.",
            }
        }
        section.panel {
            h2 { "Accounts" }
            table {
                thead { tr { th { "User" } th { "State" } th { "Signs in with" } th { "Since" } th {} } }
                tbody {
                    @for u in &users {
                        @let ids = state.db.identities(u.id).unwrap_or_default();
                        @let is_admin = auth::is_admin(&state, u.id);
                        tr {
                            td { (u.username) @if is_admin { " " span.tag { "admin" } } }
                            td { @if u.state == UserState::Pending { span.tag.warn { "pending" } } @else { (u.state.as_str()) } }
                            td { @for (n, i) in ids.iter().enumerate() { @if n > 0 { ", " } (Provider::of_key(&i.key)) " " span.muted { (i.display) } } }
                            td { (date(u.created)) }
                            td {
                                @for action in actions(u.state, is_admin) {
                                    form.inline method="post" action=(path(&format!("/admin/users/{}/{action}", u.id))) {
                                        (csrf)
                                        button.link type="submit" { (action) }
                                    }
                                    " "
                                }
                            }
                        }
                    }
                }
            }
        }
        section.panel {
            h2 { "Invites" }
            p.muted { "An invite link creates one approved account, and works for " (INVITE_DAYS) " days." }
            form.row method="post" action=(path("/admin/invites")) {
                (csrf)
                input name="note" maxlength="200" placeholder="Who it is for" aria-label="Note";
                button type="submit" { "Create invite" }
            }
            @if !invites.is_empty() {
                table {
                    thead { tr { th { "For" } th { "Made by" } th { "Status" } th {} } }
                    tbody {
                        @for i in &invites {
                            tr {
                                td { (i.note) }
                                td { (i.created_by.as_deref().unwrap_or("")) }
                                td {
                                    @if let Some(u) = &i.used_by { "used by " (u) }
                                    @else if i.expires <= now { "expired" }
                                    @else { "open until " (date(i.expires)) }
                                }
                                td {
                                    @if i.used_by.is_none() {
                                        form.inline method="post" action=(path(&format!("/admin/invites/{}/revoke", i.id))) {
                                            (csrf)
                                            button.link type="submit" { "Revoke" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        section.panel {
            h2 { "Teams" }
            p.muted {
                "Give a user a team under any name, including owners that already have packages here. "
                "That is how existing packages get a team that can update them."
            }
            form.row method="post" action=(path("/admin/teams")) {
                (csrf)
                input name="name" required maxlength="64" pattern="[A-Za-z0-9_]+" placeholder="TeamName" aria-label="Team name";
                input name="owner" required placeholder="owner's username" aria-label="Owner's username";
                button type="submit" { "Create team" }
            }
            @if !teams.is_empty() {
                table {
                    thead { tr { th { "Team" } th { "Members" } th {} } }
                    tbody {
                        @for (t, count) in &teams {
                            tr {
                                td { a href=(path(&format!("/teams/{}/", t.name))) { (t.name) } }
                                td { (count) }
                                td {
                                    form.inline method="post" action=(path(&format!("/admin/teams/{}/delete", t.id))) {
                                        (csrf)
                                        button.link type="submit" { "Delete" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        section.panel {
            h2 { "Recent uploads" }
            @if uploads.is_empty() { p.muted { "None yet." } }
            @else {
                table {
                    thead { tr { th { "When" } th { "Version" } th { "Community" } th { "By" } } }
                    tbody {
                        @for u in &uploads {
                            tr { td { (date(u.at)) } td { code { (u.full_name) } } td { (u.community) } td { (u.uploader) } }
                        }
                    }
                }
            }
        }
    };
    pages::private_page(&state, Some(&viewer), "Admin", body)
}

fn actions(state: UserState, is_admin: bool) -> &'static [&'static str] {
    match (state, is_admin) {
        (_, true) => &[],
        (UserState::Pending, _) => &["approve", "disable"],
        (UserState::Active, _) => &["disable"],
        (UserState::Disabled, _) => &["enable"],
    }
}

async fn user_action(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path((id, action)): Path<(i64, String)>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnly>,
) -> Response {
    let viewer = match admin_form(&state, viewer, &headers, &form.csrf) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let user = match state.db.user(id) {
        Ok(Some(user)) => user,
        Ok(None) => return pages::not_found(&state, Some(&viewer), "There is no such account."),
        Err(e) => return internal(&state, &viewer, &e),
    };
    if auth::is_admin(&state, id) {
        let message = "Admins come from the server's config; change it there.";
        return pages::message(&state, Some(&viewer), StatusCode::CONFLICT, "Admin", message);
    }
    let result = match action.as_str() {
        "approve" | "enable" => state.db.set_state(id, UserState::Active),
        "disable" => state
            .db
            .set_state(id, UserState::Disabled)
            .and_then(|()| state.db.delete_sessions(id, None))
            .and_then(|()| state.db.delete_tokens(id)),
        _ => return pages::not_found(&state, Some(&viewer), "There is no such action."),
    };
    if let Err(e) = result {
        return internal(&state, &viewer, &e);
    }
    info!(admin = %viewer.user.username, "{action} {}", user.username);
    let notice = match action.as_str() {
        "approve" => "approved",
        "enable" => "enabled",
        _ => "disabled",
    };
    see_other(&state, &format!("/admin/?n={notice}"), Vec::new())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct InviteForm {
    csrf: String,
    note: String,
}

async fn create_invite(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    headers: HeaderMap,
    Form(form): Form<InviteForm>,
) -> Response {
    let viewer = match admin_form(&state, viewer, &headers, &form.csrf) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let code = random_secret();
    let note: String = form.note.trim().chars().take(200).collect();
    if let Err(e) = state.db.create_invite(&hash_secret(&code), viewer.user.id, &note, db::now() + INVITE_DAYS * 86400)
    {
        return internal(&state, &viewer, &e);
    }
    info!(admin = %viewer.user.username, "invite created for {note:?}");
    let link = state.urls.path(&format!("/invite/{code}/"));
    let body = html! {
        h1 { "Invite created" }
        p { "Send this link to " @if note.is_empty() { "the person you are inviting" } @else { strong { (note) } } ". "
            "It creates one approved account and works for " (INVITE_DAYS) " days. It is not shown again." }
        pre.token { code { (link) } }
        p { a href=(state.urls.path("/admin/")) { "Back to admin" } }
    };
    pages::private_page(&state, Some(&viewer), "Invite created", body)
}

async fn revoke_invite(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnly>,
) -> Response {
    let viewer = match admin_form(&state, viewer, &headers, &form.csrf) {
        Ok(v) => v,
        Err(res) => return res,
    };
    match state.db.delete_invite(id) {
        Ok(()) => see_other(&state, "/admin/?n=invite-revoked", Vec::new()),
        Err(e) => internal(&state, &viewer, &e),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TeamForm {
    csrf: String,
    name: String,
    owner: String,
}

async fn create_team(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    headers: HeaderMap,
    Form(form): Form<TeamForm>,
) -> Response {
    let viewer = match admin_form(&state, viewer, &headers, &form.csrf) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let name = form.name.trim();
    if !is_team_name(name) {
        return see_other(&state, "/admin/?n=bad-team", Vec::new());
    }
    let owner = match state.db.user_by_name(form.owner.trim()) {
        Ok(Some(user)) => user,
        Ok(None) => return see_other(&state, "/admin/?n=no-user", Vec::new()),
        Err(e) => return internal(&state, &viewer, &e),
    };
    match state.db.create_team(name, owner.id) {
        Ok(team) => {
            info!(admin = %viewer.user.username, "team {} created for {}", team.name, owner.username);
            see_other(&state, "/admin/?n=team-created", Vec::new())
        }
        Err(e) if is_unique_violation(&e) => see_other(&state, "/admin/?n=team-taken", Vec::new()),
        Err(e) => internal(&state, &viewer, &e),
    }
}

async fn delete_team(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnly>,
) -> Response {
    let viewer = match admin_form(&state, viewer, &headers, &form.csrf) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let team = state.db.team(id).ok().flatten();
    match state.db.delete_team(id) {
        Ok(()) => {
            if let Some(team) = team {
                info!(admin = %viewer.user.username, "team {} deleted", team.name);
            }
            see_other(&state, "/admin/?n=team-deleted", Vec::new())
        }
        Err(e) => internal(&state, &viewer, &e),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DeprecateForm {
    csrf: String,
    deprecated: bool,
}

async fn deprecate(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path((c, owner, name)): Path<(String, String, String)>,
    headers: HeaderMap,
    Form(form): Form<DeprecateForm>,
) -> Response {
    let page = format!("/c/{c}/p/{owner}/{name}/");
    let viewer = match auth::require(&state, viewer, &page) {
        Ok(v) => v,
        Err(res) => return res,
    };
    if let Err(res) = check_form(&state, &headers, Some(&viewer), &form.csrf) {
        return res;
    }
    if state.index().community(&c).and_then(|community| community.package(&owner, &name)).is_none() {
        return pages::not_found(&state, Some(&viewer), "There is no such package.");
    }
    if !(viewer.is_admin || viewer.member_of(&owner)) {
        let message = format!("Only members of the team {owner} and admins can deprecate this package.");
        return pages::message(&state, Some(&viewer), StatusCode::FORBIDDEN, "Deprecate", &message);
    }
    let path = state.config.packages_dir.join(&c).join(metadata::FILE_NAME);
    let saved = {
        // Publishes rewrite the same file.
        let _one_at_a_time = state.publish_lock.lock().await;
        metadata::load(&path).and_then(|mut stored| {
            let update = PackageMeta { deprecated: Some(form.deprecated), ..Default::default() };
            metadata::merge(&mut stored, [(format!("{owner}-{name}"), update)].into());
            metadata::save(&path, &stored).map_err(|e| e.to_string())
        })
    };
    if let Err(e) = saved {
        error!("updating {}: {e}", path.display());
        let message = format!("The server's {} could not be updated: {e}", metadata::FILE_NAME);
        return pages::message(&state, Some(&viewer), StatusCode::CONFLICT, "Deprecate", &message);
    }
    state.rescan().await;
    info!(username = %viewer.user.username, community = %c, "{owner}-{name} deprecated: {}", form.deprecated);
    see_other(&state, &page, Vec::new())
}

async fn remove_version(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path((c, owner, name, version)): Path<(String, String, String, String)>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnly>,
) -> Response {
    let viewer = match admin_form(&state, viewer, &headers, &form.csrf) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let file = state
        .index()
        .community(&c)
        .and_then(|community| community.package(&owner, &name))
        .and_then(|p| p.version(&version))
        .map(|v| v.file.path.clone());
    let Some(file) = file else { return pages::not_found(&state, Some(&viewer), "There is no such version.") };
    let removed_dir = state.config.data_dir.join("removed").join(&c);
    let moved = {
        let _one_at_a_time = state.publish_lock.lock().await;
        move_aside(&file, &removed_dir)
    };
    match moved {
        Ok(to) => info!(admin = %viewer.user.username, "removed {owner}-{name}-{version} to {}", to.display()),
        Err(e) => return internal(&state, &viewer, &format!("removing {}: {e}", file.display())),
    }
    state.rescan().await;
    let still_listed = state.index().community(&c).and_then(|community| community.package(&owner, &name)).is_some();
    if still_listed {
        see_other(&state, &format!("/c/{c}/p/{owner}/{name}/"), Vec::new())
    } else {
        see_other(&state, &format!("/c/{c}/"), Vec::new())
    }
}

/// Moves the zip out of the packages folder into `dir`, keeping it for an admin to restore by hand.
fn move_aside(file: &FsPath, dir: &FsPath) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut to = dir.join(&name);
    if to.exists() {
        to = dir.join(format!("{}-{name}", db::now()));
    }
    if std::fs::rename(file, &to).is_err() {
        // The packages and data folders can be on different volumes (two Docker mounts), where rename fails.
        std::fs::copy(file, &to)?;
        std::fs::remove_file(file)?;
    }
    Ok(to)
}

#[cfg(test)]
mod tests {
    use crate::db::UserState;
    use crate::testutil::*;

    async fn server() -> TestServer {
        TestServer::new(
            |c| {
                accounts_on(c);
                c.admins = vec![FIRST_ACCOUNT_KEY.into()];
            },
            &[
                ("valheim/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[])),
                ("valheim/Team-Mod-1.1.0.zip", package_zip("Mod", "1.1.0", &[])),
            ],
        )
        .await
    }

    #[tokio::test]
    async fn only_admins_see_the_admin_page() {
        let s = server().await;
        let admin = s.account("admin", UserState::Active);
        let me = s.account("me", UserState::Active);
        assert_eq!(s.get("/admin/").await.status, 404);
        assert_eq!(s.get_as("/admin/", &me).await.status, 404);
        assert_eq!(s.post_form("/admin/invites", Some(&me), &[("note", "x")]).await.status, 404);
        assert_eq!(s.post_form(&format!("/admin/users/{}/disable", admin.user_id), Some(&me), &[]).await.status, 404);
        assert!(!s.get_as("/", &me).await.text().contains("/admin/"));

        let page = s.get_as("/admin/", &admin).await;
        assert_eq!(page.status, 200);
        assert_eq!(page.headers["cache-control"], "no-store");
        assert!(page.text().contains("me"));
    }

    #[tokio::test]
    async fn approving_disabling_and_invites() {
        let s = server().await;
        let admin = s.account("admin", UserState::Active);
        let waiting = s.account("waiting", UserState::Pending);
        s.state.db.create_token(waiting.user_id, "hash", "ci").unwrap();

        let res = s.post_form(&format!("/admin/users/{}/approve", waiting.user_id), Some(&admin), &[]).await;
        assert!(res.location().ends_with("n=approved"));
        assert_eq!(s.state.db.user(waiting.user_id).unwrap().unwrap().state, UserState::Active);

        let res = s.post_form(&format!("/admin/users/{}/disable", waiting.user_id), Some(&admin), &[]).await;
        assert!(res.location().ends_with("n=disabled"));
        assert_eq!(s.get_as("/account/", &waiting).await.status, 303, "signed out");
        assert!(s.state.db.tokens(waiting.user_id).unwrap().is_empty());
        let res = s.post_form(&format!("/admin/users/{}/disable", admin.user_id), Some(&admin), &[]).await;
        assert_eq!(res.status, 409, "admins come from the config");

        let page = s.post_form("/admin/invites", Some(&admin), &[("note", "for Sam")]).await;
        assert_eq!(page.status, 200);
        let invite = link(&page.text(), "http://modhost.test/invite/").replace("http://modhost.test", "");
        let invite = invite.split('<').next().unwrap().to_string();
        assert_eq!(s.get(&invite).await.status, 200, "{invite}");
        let listed = s.state.db.invites().unwrap();
        assert_eq!(listed[0].note, "for Sam");
        s.post_form(&format!("/admin/invites/{}/revoke", listed[0].id), Some(&admin), &[]).await;
        assert_eq!(s.get(&invite).await.status, 410);
    }

    #[tokio::test]
    async fn the_team_deprecates_and_an_admin_removes_versions() {
        let s = server().await;
        let admin = s.account("admin", UserState::Active);
        let member = s.account("member", UserState::Active);
        let outsider = s.account("outsider", UserState::Active);
        s.post_form("/admin/teams", Some(&admin), &[("name", "Team"), ("owner", "member")]).await;

        let page = s.get_as("/c/valheim/p/Team/Mod/", &member).await;
        assert!(page.text().contains("Deprecate") && !page.text().contains("/remove"));
        assert!(!s.get_as("/c/valheim/p/Team/Mod/", &outsider).await.text().contains("Deprecate"));

        let deprecate = "/c/valheim/p/Team/Mod/deprecate";
        assert_eq!(s.post_form(deprecate, Some(&outsider), &[("deprecated", "true")]).await.status, 403);
        let res = s.post_form(deprecate, Some(&member), &[("deprecated", "true")]).await;
        assert_eq!(res.status, 303, "{}", res.text());
        let yaml = std::fs::read_to_string(s.packages().join("valheim/packages.yaml")).unwrap();
        assert!(yaml.contains("Team-Mod:") && yaml.contains("deprecated: true"), "{yaml}");
        let listed = s.get("/api/v2/communities/valheim/packages/Team/Mod").await.json();
        assert_eq!(listed["is_deprecated"], true, "{listed}");
        s.post_form(deprecate, Some(&member), &[("deprecated", "false")]).await;
        assert_eq!(s.get("/api/v2/communities/valheim/packages/Team/Mod").await.json()["is_deprecated"], false);

        let remove = "/c/valheim/p/Team/Mod/1.0.0/remove";
        assert_eq!(s.post_form(remove, Some(&member), &[]).await.status, 404);
        assert!(s.get_as("/c/valheim/p/Team/Mod/", &admin).await.text().contains("1.0.0/remove"));
        let res = s.post_form(remove, Some(&admin), &[]).await;
        assert_eq!(res.location(), "http://modhost.test/c/valheim/p/Team/Mod/");
        assert!(!s.packages().join("valheim/Team-Mod-1.0.0.zip").exists());
        assert!(s.data().join("removed/valheim/Team-Mod-1.0.0.zip").exists());
        assert_eq!(s.get("/api/v2/communities/valheim/packages/Team/Mod/1.0.0").await.status, 404);
        assert_eq!(s.get("/api/v2/communities/valheim/packages/Team/Mod/1.1.0").await.status, 200);

        let res = s.post_form("/c/valheim/p/Team/Mod/1.1.0/remove", Some(&admin), &[]).await;
        assert_eq!(res.location(), "http://modhost.test/c/valheim/", "the last version takes the package with it");
        assert_eq!(s.get("/api/v2/communities/valheim/packages/Team/Mod").await.status, 404);
    }
}
