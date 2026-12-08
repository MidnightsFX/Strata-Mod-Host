//! Uploading from the website: pick a team and a zip. It publishes exactly like the API.

use std::sync::Arc;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Multipart, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use maud::html;

use crate::auth::{MaybeViewer, Viewer, check_form, csrf_field, require};
use crate::pages;
use crate::publish::{Uploader, community_dir, publish_upload, receive};
use crate::server::AppState;
use crate::v2::ApiError;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/upload/", get(choose_community))
        .route("/c/{c}/upload/", get(upload_form).post(upload).layer(DefaultBodyLimit::disable()))
}

fn waiting(state: &AppState, viewer: &Viewer) -> Response {
    let message = "Your account is waiting for an admin's approval. You can upload once it is approved.";
    pages::message(state, Some(viewer), StatusCode::FORBIDDEN, "Upload", message)
}

async fn choose_community(State(state): State<Arc<AppState>>, MaybeViewer(viewer): MaybeViewer) -> Response {
    let viewer = match require(&state, viewer, "/upload/") {
        Ok(v) => v,
        Err(res) => return res,
    };
    if !viewer.active() {
        return waiting(&state, &viewer);
    }
    let index = state.index();
    let body = html! {
        h1 { "Upload" }
        p { "Choose the community to upload to." }
        (pages::game_cards(&state, index.communities.iter().filter(|c| c.serves_packages), |c| state.urls.path(&format!("/c/{}/upload/", c.id))))
    };
    pages::private_page(&state, Some(&viewer), "Upload", body)
}

fn form_page(state: &AppState, viewer: &Viewer, c: &str, name: &str, error: Option<&ApiError>) -> Response {
    let teams = viewer.team_names();
    let body = html! {
        nav.crumbs { a href=(state.urls.community_page(c)) { (name) } }
        h1 { "Upload to " (name) }
        @if let Some(e) = error {
            div.error {
                p { (e.message()) }
                @if !e.files().is_empty() {
                    ul { @for f in e.files() { li { code { (f.file) } ": " (f.error) } } }
                }
            }
        }
        @if teams.is_empty() {
            p {
                "You need a team to upload. A team's name is the owner in " code { "Owner-Name-1.2.3" } ". "
                a href={ (state.urls.path("/account/")) "#teams" } { "Create one on your account page." }
            }
        } @else {
            // The CSRF field comes first, so it is checked before the file is read.
            form.stack method="post" enctype="multipart/form-data" action=(state.urls.path(&format!("/c/{c}/upload/"))) {
                (csrf_field(viewer))
                label { "Team"
                    select name="owner" {
                        @for t in &teams { option value=(t) { (t) } }
                    }
                }
                label { "Package zip" input type="file" name="file" accept=".zip,application/zip" required; }
                button type="submit" { "Upload" }
            }
            p.muted {
                "A zip with " code { "manifest.json" } " at its root is one package. A zip of package zips, with an optional "
                code { "packages.json" } " for categories and other listing details, publishes several at once. "
                "Published versions cannot be replaced, so bump the version number for every upload."
            }
            p.muted { "To upload from a script, create an API token on your account page." }
        }
    };
    let mut res = pages::private_page(state, Some(viewer), "Upload", body);
    if let Some(e) = error {
        *res.status_mut() = e.status();
    }
    res
}

async fn upload_form(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path(c): Path<String>,
) -> Response {
    let viewer = match require(&state, viewer, &format!("/c/{c}/upload/")) {
        Ok(v) => v,
        Err(res) => return res,
    };
    if !viewer.active() {
        return waiting(&state, &viewer);
    }
    let index = state.index();
    let Some(community) = index.community(&c).filter(|c| c.serves_packages) else {
        return pages::not_found(&state, Some(&viewer), &format!("There is no community {c} to upload to."));
    };
    form_page(&state, &viewer, &c, &community.name, None)
}

async fn upload(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path(c): Path<String>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    let viewer = match require(&state, viewer, &format!("/c/{c}/upload/")) {
        Ok(v) => v,
        Err(res) => return res,
    };
    if !viewer.active() {
        return waiting(&state, &viewer);
    }
    let index = state.index();
    let Some(community) = index.community(&c).filter(|c| c.serves_packages) else {
        return pages::not_found(&state, Some(&viewer), &format!("There is no community {c} to upload to."));
    };
    let again = |e: ApiError| form_page(&state, &viewer, &c, &community.name, Some(&e));

    let (mut csrf, mut owner, mut file) = (String::new(), String::new(), None);
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(e) => return again(ApiError::bad_request(format!("reading the upload failed: {e}"))),
        };
        let name = field.name().unwrap_or_default().to_string();
        match name.as_str() {
            "csrf" => csrf = field.text().await.unwrap_or_default(),
            "owner" => owner = field.text().await.unwrap_or_default(),
            "file" if field.file_name().is_some_and(|n| !n.is_empty()) => {
                if let Err(res) = check_form(&state, &headers, Some(&viewer), &csrf) {
                    return res;
                }
                let dir = match community_dir(&state, &c).await {
                    Ok(dir) => dir,
                    Err(e) => return again(e),
                };
                match receive(field, &dir, state.config.max_upload_mb << 20).await {
                    Ok(temp) => file = Some(temp),
                    Err(e) => return again(e),
                }
            }
            _ => {}
        }
    }
    if let Err(res) = check_form(&state, &headers, Some(&viewer), &csrf) {
        return res;
    }
    let Some(file) = file else { return again(ApiError::bad_request("Choose a zip file to upload.")) };
    if !viewer.member_of(&owner) {
        return again(ApiError::new(StatusCode::FORBIDDEN, "Choose one of your teams."));
    }
    let uploader =
        Uploader::User { id: viewer.user.id, username: viewer.user.username.clone(), teams: viewer.team_names() };
    let outcome = match publish_upload(&state, &c, &uploader, Some(owner), file).await {
        Ok(outcome) => outcome,
        Err(e) => return again(e),
    };
    let body = html! {
        nav.crumbs { a href=(state.urls.community_page(&c)) { (community.name) } }
        h1 { "Published" }
        @if !outcome.published.is_empty() {
            ul {
                @for (o, n, v) in &outcome.published {
                    li { a href=(state.urls.package_page(&c, o, n)) { (o) "-" (n) " " (v) } }
                }
            }
        }
        @if !outcome.metadata_updated.is_empty() {
            p { "Listing details updated for " (outcome.metadata_updated.join(", ")) "." }
        }
        p { a href=(state.urls.path(&format!("/c/{c}/upload/"))) { "Upload another" } }
    };
    let mut res = pages::private_page(&state, Some(&viewer), "Published", body);
    *res.status_mut() = StatusCode::CREATED;
    res
}

#[cfg(test)]
mod tests {
    use crate::db::UserState;
    use crate::testutil::*;

    async fn server() -> TestServer {
        TestServer::new(
            |c| {
                accounts_on(c);
                c.max_upload_mb = 1;
            },
            &[("valheim/Team-Old-1.0.0.zip", package_zip("Old", "1.0.0", &[]))],
        )
        .await
    }

    fn form(session: &Session, owner: &str, zip: &[u8]) -> (String, Vec<u8>) {
        multipart(&[("csrf", &session.csrf), ("owner", owner)], Some(("Mod.zip", zip)))
    }

    #[tokio::test]
    async fn a_member_uploads_for_their_team() {
        let s = server().await;
        let me = s.account("me", UserState::Active);
        s.state.db.create_team("Mine", me.user_id).unwrap();
        let choose = s.get_as("/upload/", &me).await.text();
        assert!(choose.contains("href=\"http://modhost.test/c/valheim/upload/\">Valheim</a>"), "{choose}");
        let page = s.get_as("/c/valheim/upload/", &me).await;
        assert_eq!(page.status, 200);
        assert!(page.text().contains("<option value=\"Mine\">"), "{}", page.text());

        let res =
            s.post_multipart("/c/valheim/upload/", &me, form(&me, "Mine", &package_zip("Mod", "1.0.0", &[]))).await;
        assert_eq!(res.status, 201, "{}", res.text());
        assert!(res.text().contains("Mine-Mod 1.0.0"), "{}", res.text());
        assert!(s.packages().join("valheim/Mine-Mod-1.0.0.zip").exists());
        assert_eq!(s.get("/api/v2/communities/valheim/packages/Mine/Mod/1.0.0").await.status, 200);

        let again =
            s.post_multipart("/c/valheim/upload/", &me, form(&me, "Mine", &package_zip("Mod", "1.0.0", &[]))).await;
        assert_eq!(again.status, 409, "{}", again.text());
        assert!(again.text().contains("bump the version"), "the form shows why");

        let theirs =
            s.post_multipart("/c/valheim/upload/", &me, form(&me, "Team", &package_zip("New", "1.0.0", &[]))).await;
        assert_eq!(theirs.status, 403);
        assert!(!s.packages().join("valheim/Team-New-1.0.0.zip").exists());
        assert!(s.leftovers("valheim").is_empty());
    }

    #[tokio::test]
    async fn uploads_need_the_csrf_token_and_fit_the_limit() {
        let s = server().await;
        let me = s.account("me", UserState::Active);
        s.state.db.create_team("Mine", me.user_id).unwrap();

        let stale = Session { user_id: me.user_id, cookie: me.cookie.clone(), csrf: "stale".into() };
        let res =
            s.post_multipart("/c/valheim/upload/", &me, form(&stale, "Mine", &package_zip("Mod", "1.0.0", &[]))).await;
        assert_eq!(res.status, 403);
        assert!(!s.packages().join("valheim/Mine-Mod-1.0.0.zip").exists());

        let mut noise = vec![0u8; 3 << 20];
        getrandom::fill(&mut noise).unwrap();
        let big = package_zip_with(&manifest("Big", "1.0.0", &[]), &[("plugins/Big.dll", &noise)]);
        let res = s.post_multipart("/c/valheim/upload/", &me, form(&me, "Mine", &big)).await;
        assert_eq!(res.status, 413, "{}", res.text());
        assert!(s.leftovers("valheim").is_empty(), "{:?}", s.leftovers("valheim"));

        let anonymous = s.get("/c/valheim/upload/").await;
        assert_eq!(anonymous.status, 303);
        assert!(anonymous.location().starts_with("http://modhost.test/signin/?next="));
    }

    #[tokio::test]
    async fn a_pending_account_uploads_once_approved() {
        let s = server().await;
        let me = s.account("me", UserState::Pending);
        s.state.db.create_team("Mine", me.user_id).unwrap();
        let zip = package_zip("Mod", "1.0.0", &[]);
        assert_eq!(s.get_as("/c/valheim/upload/", &me).await.status, 403);
        assert_eq!(s.post_multipart("/c/valheim/upload/", &me, form(&me, "Mine", &zip)).await.status, 403);
        assert!(!s.get("/c/valheim/").await.text().contains("Upload a package"));

        s.state.db.set_state(me.user_id, UserState::Active).unwrap();
        assert!(s.get_as("/c/valheim/", &me).await.text().contains("Upload a package"));
        assert_eq!(s.post_multipart("/c/valheim/upload/", &me, form(&me, "Mine", &zip)).await.status, 201);
    }
}
