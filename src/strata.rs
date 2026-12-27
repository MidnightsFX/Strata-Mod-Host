//! The Strata mod manager buttons: strata:// links that have Strata add a community of this server
//! as a mod source or follow a modpack, and a download of Strata's latest GitHub release, which the
//! server looks up now and then.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use maud::{Markup, html};
use serde::{Deserialize, Serialize};
use tokio::time::MissedTickBehavior;
use tracing::{info, warn};

use crate::auth::MaybeViewer;
use crate::config::{Config, STRATA_REPO, strata_game};
use crate::index::Community;
use crate::pages::{self, human_size};
use crate::server::{AppState, lock, write_atomic};

/// Unauthenticated GitHub API calls are limited to 60 an hour, and answers to a matching ETag do
/// not count, so hourly checks leave room for other software on the same address.
const CHECK_EVERY: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    /// The release's page on GitHub, with its notes.
    pub page: String,
    pub windows: Option<Asset>,
    pub appimage: Option<Asset>,
    pub deb: Option<Asset>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

/// GitHub's last answer, also kept in the data folder so a restarted server offers the download at once.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReleaseCache {
    repo: String,
    etag: Option<String>,
    release: Option<Release>,
    #[serde(skip)]
    checked_since_start: bool,
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

fn cache_path(config: &Config) -> std::path::PathBuf {
    config.data_dir.join("strata-release.json")
}

/// The saved answer, unless it is missing, unreadable or for another repository.
pub fn load_cache(config: &Config) -> ReleaseCache {
    let repo = config.strata.github_repo.clone().unwrap_or_default();
    std::fs::read(cache_path(config))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ReleaseCache>(&bytes).ok())
        .filter(|c| c.repo == repo)
        .unwrap_or(ReleaseCache { repo, ..ReleaseCache::default() })
}

pub fn release(state: &AppState) -> Option<Release> {
    lock(&state.strata).release.clone()
}

fn from_github(r: GithubRelease, repo: &str) -> Release {
    let pick = |suffix: &str| {
        r.assets
            .iter()
            .find(|a| a.name.to_ascii_lowercase().ends_with(suffix) && a.browser_download_url.starts_with("https://"))
            .map(|a| Asset { name: a.name.clone(), url: a.browser_download_url.clone(), size: a.size })
    };
    let page = if r.html_url.starts_with("https://") {
        r.html_url.clone()
    } else {
        format!("https://github.com/{repo}/releases")
    };
    Release {
        version: r.tag_name.trim_start_matches('v').to_string(),
        page,
        windows: pick("-setup.exe").or_else(|| pick(".msi")),
        appimage: pick(".appimage"),
        deb: pick(".deb"),
    }
}

/// Asks GitHub for the configured repository's latest release and keeps the answer. Failures keep
/// the last answer; a 404 (no release, or a private repository) clears it.
pub async fn check_release(state: &AppState) {
    let Some(repo) = state.config.strata.github_repo.clone() else { return };
    let url = format!("{}/repos/{repo}/releases/latest", state.endpoints.github_api);
    let etag = lock(&state.strata).etag.clone();
    let mut req = state.http.get(&url).header(header::ACCEPT, "application/vnd.github+json");
    if let Some(etag) = &etag {
        req = req.header(header::IF_NONE_MATCH, etag);
    }
    let res = match req.send().await {
        Ok(res) => res,
        Err(e) => {
            warn!("looking up Strata's latest release failed: {e}");
            return;
        }
    };
    let mut new = match res.status() {
        StatusCode::NOT_MODIFIED => return,
        StatusCode::NOT_FOUND => ReleaseCache { repo: repo.clone(), ..ReleaseCache::default() },
        s if s.is_success() => {
            let etag = res.headers().get(header::ETAG).and_then(|v| v.to_str().ok()).map(str::to_string);
            match res.json::<GithubRelease>().await {
                Ok(r) => ReleaseCache {
                    release: Some(from_github(r, &repo)),
                    etag,
                    repo: repo.clone(),
                    ..ReleaseCache::default()
                },
                Err(e) => {
                    warn!("GitHub's answer about Strata's latest release was unreadable: {e}");
                    return;
                }
            }
        }
        s => {
            warn!("GitHub answered {s} when asked for Strata's latest release");
            return;
        }
    };
    new.checked_since_start = true;
    let (changed, first) = {
        let old = lock(&state.strata);
        (old.release != new.release, !old.checked_since_start)
    };
    if changed || first && new.release.is_none() {
        match &new.release {
            Some(r) => info!("Strata download: version {} from {repo}", r.version),
            None => info!("{repo} has no public release, so the Strata download button leads to /strata/"),
        }
    }
    let path = cache_path(&state.config);
    if let Err(e) = write_atomic(&path, &serde_json::to_vec_pretty(&new).expect("cache serializes")) {
        warn!(file = %path.display(), "saving Strata's release failed: {e}");
    }
    *lock(&state.strata) = new;
}

pub async fn run_release_checks(state: Arc<AppState>) {
    if state.config.strata.github_repo.is_none() {
        return;
    }
    let mut tick = tokio::time::interval(CHECK_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        check_release(&state).await;
    }
}

/// Whether Strata installs this community's packages from mod servers. Strata names games by community id, so an
/// add-source link for any other community would only get an error from it.
pub fn adds_source(c: &Community) -> bool {
    c.serves_packages && strata_game(&c.id).is_some_and(|g| g.installs_packages)
}

/// Opens Strata, which offers to add `community` of this server to its mod sources.
pub fn add_source_link(state: &AppState, community: &str) -> String {
    let query = [
        ("url", state.config.public_url.as_str()),
        ("community", community),
        ("name", state.config.site_name.as_str()),
    ];
    format!("strata://add-source?{}", serde_urlencoded::to_string(query).unwrap_or_default())
}

/// Opens Strata, which offers to make a profile that follows the modpack.
pub fn modpack_link(state: &AppState, community: &str, owner: &str, name: &str) -> String {
    let query =
        [("server", state.config.public_url.as_str()), ("community", community), ("owner", owner), ("name", name)];
    format!("strata://modpack?{}", serde_urlencoded::to_string(query).unwrap_or_default())
}

/// Strata's releases on GitHub, for when the server has no release to offer.
fn releases_url(state: &AppState) -> String {
    format!("https://github.com/{}/releases/latest", state.config.strata.github_repo.as_deref().unwrap_or(STRATA_REPO))
}

/// The buttons at the top of the home and community pages. Without a release to offer, the download
/// button leads to the Strata page, which links to Strata's releases on GitHub.
pub fn buttons(state: &AppState, community: Option<&Community>) -> Markup {
    let help = state.urls.path("/strata/");
    let installer = release(state).and_then(|r| r.windows.map(|a| (r.version, a)));
    html! {
        div.strata {
            @if let Some(c) = community.filter(|c| adds_source(c)) {
                a.button href=(add_source_link(state, &c.id)) title="Opens Strata and adds this server to its mod sources" {
                    "Add to Strata Modmanager"
                }
            }
            @if let Some((version, a)) = &installer {
                a.button.secondary href=(a.url) title={ "Strata " (version) " for Windows" } { "Download Strata Modmanager" }
            } @else {
                a.button.secondary href=(help) { "Download Strata Modmanager" }
            }
            a.muted href=(help) { "Other downloads and help" }
        }
    }
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/strata/", get(strata_page))
}

async fn strata_page(State(state): State<Arc<AppState>>, MaybeViewer(viewer): MaybeViewer) -> Response {
    let index = state.index();
    let communities: Vec<&str> = index.communities.iter().filter(|c| adds_source(c)).map(|c| c.id.as_str()).collect();
    let file = |label: &str, a: &Asset| {
        html! { li { a href=(a.url) { (label) } " " span.muted { (a.name) ", " (human_size(a.size)) } } }
    };
    let body = html! {
        h1 { "Strata Mod Manager" }
        p { "Strata installs, updates and launches mods, and can install them straight from this server." }
        h2 { "Download" }
        @if let Some(r) = release(&state) {
            p { "Strata " (r.version) ". " a href=(r.page) { "Release notes" } }
            ul {
                @if let Some(a) = &r.windows { (file("Windows installer", a)) }
                @if let Some(a) = &r.appimage { (file("Linux AppImage", a)) }
                @if let Some(a) = &r.deb { (file("Debian and Ubuntu package", a)) }
            }
        } @else {
            p { "Download Strata from its " a href=(releases_url(&state)) { "releases on GitHub" } "." }
        }
        @if !communities.is_empty() {
            h2 { "Adding this server to Strata" }
            p {
                "With Strata installed, the " strong { "Add to Strata Modmanager" } " button does this in one click. "
                "To do it by hand, open Strata's Settings, choose " strong { "Add a source…" } " under Mod sources, "
                "enter the following, then " strong { "Check and add" } " and " strong { "Save settings" } "."
            }
            @for c in communities {
                dl.source {
                    dt { "Name" } dd { code { (state.config.site_name) } }
                    dt { "Address" } dd { code { (state.config.public_url) } }
                    dt { "Community" } dd { code { (c) } }
                }
            }
        }
    };
    pages::page(&state, viewer.as_ref(), "Strata", body)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};

    use axum::Json;
    use axum::http::HeaderMap;
    use axum::response::IntoResponse;
    use serde_json::json;

    use super::*;
    use crate::auth::Endpoints;
    use crate::server::Services;
    use crate::testutil::*;

    const REPO: &str = "Owner/Strata";

    fn github_release(assets: serde_json::Value) -> GithubRelease {
        serde_json::from_value(json!({
            "tag_name": "v0.3.0",
            "html_url": "https://github.com/Owner/Strata/releases/tag/v0.3.0",
            "assets": assets,
        }))
        .unwrap()
    }

    #[test]
    fn picks_the_installers() {
        let asset = |name: &str| json!({"name": name, "browser_download_url": format!("https://github.com/{REPO}/releases/download/v0.3.0/{name}"), "size": 2048});
        let r = from_github(
            github_release(json!([
                asset("SHA256SUMS.txt"),
                asset("strata_0.3.0_amd64.deb"),
                asset("strata_0.3.0_amd64.AppImage"),
                asset("strata_0.3.0_x64-setup.exe"),
            ])),
            REPO,
        );
        assert_eq!(r.version, "0.3.0");
        assert_eq!(r.windows.unwrap().name, "strata_0.3.0_x64-setup.exe");
        assert_eq!(r.appimage.unwrap().name, "strata_0.3.0_amd64.AppImage");
        assert_eq!(r.deb.unwrap().size, 2048);

        let odd = from_github(
            github_release(json!([{"name": "strata_x64-setup.exe", "browser_download_url": "javascript:alert(1)"}])),
            REPO,
        );
        assert!(odd.windows.is_none(), "only https downloads are offered");
    }

    /// Stands in for GitHub's latest-release endpoint. It answers `status`, honours the ETag, and
    /// counts the requests that reach it.
    async fn mock_github(status: Arc<AtomicU16>, hits: Arc<AtomicUsize>) -> String {
        let handler = move |headers: HeaderMap| async move {
            hits.fetch_add(1, Ordering::SeqCst);
            let status = StatusCode::from_u16(status.load(Ordering::SeqCst)).unwrap();
            if status != StatusCode::OK {
                return status.into_response();
            }
            if headers.get("if-none-match").is_some_and(|v| v == "\"one\"") {
                return StatusCode::NOT_MODIFIED.into_response();
            }
            let name = "strata_0.3.0_x64-setup.exe";
            let body = json!({
                "tag_name": "v0.3.0",
                "html_url": "https://github.com/Owner/Strata/releases/tag/v0.3.0",
                "assets": [
                    {"name": name, "browser_download_url": format!("https://github.com/Owner/Strata/releases/download/v0.3.0/{name}"), "size": 9_000_000},
                    {"name": "strata_0.3.0_amd64.AppImage", "browser_download_url": "https://github.com/Owner/Strata/releases/download/v0.3.0/strata_0.3.0_amd64.AppImage", "size": 90_000_000},
                ],
            });
            ([(header::ETAG, "\"one\"")], Json(body)).into_response()
        };
        let app = Router::new().route("/repos/Owner/Strata/releases/latest", get(handler));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        base
    }

    #[tokio::test]
    async fn buttons_follow_the_latest_release() {
        let status = Arc::new(AtomicU16::new(200));
        let hits = Arc::new(AtomicUsize::new(0));
        let github = mock_github(status.clone(), hits.clone()).await;
        let s = TestServer::with_endpoints(
            |c| {
                c.site_name = "Our Mods".into();
                c.strata.github_repo = Some(REPO.into());
            },
            &[("valheim/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[]))],
            Endpoints { github_api: github.clone(), ..Endpoints::default() },
        )
        .await;
        let add = "href=\"strata://add-source?url=http%3A%2F%2Fmodhost.test&amp;community=valheim&amp;name=Our+Mods\" title=\"Opens Strata and adds this server to its mod sources\">Add to Strata Modmanager</a>";
        let installer = "https://github.com/Owner/Strata/releases/download/v0.3.0/strata_0.3.0_x64-setup.exe";

        let home = s.get("/").await.text();
        assert!(home.contains(add), "{home}");
        assert!(home.contains("href=\"http://modhost.test/strata/\">Download Strata Modmanager"), "{home}");
        let page = s.get("/strata/").await.text();
        assert!(page.contains("href=\"https://github.com/Owner/Strata/releases/latest\""), "{page}");

        check_release(&s.state).await;
        let list = s.get("/c/valheim/").await.text();
        assert!(list.contains(add) && list.contains(&format!("href=\"{installer}\"")), "{list}");
        let page = s.get("/strata/").await.text();
        assert!(page.contains("Strata 0.3.0") && page.contains("Linux AppImage") && page.contains("85.8 MB"), "{page}");
        assert!(!page.contains("Debian"));

        check_release(&s.state).await;
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert!(release(&s.state).is_some(), "a 304 keeps the release");

        let restarted = AppState::with_services(
            (*s.state.config).clone(),
            Services { mailer: crate::email::Mailer::Memory(Default::default()), endpoints: Endpoints::default() },
        )
        .unwrap();
        assert_eq!(release(&restarted).unwrap().version, "0.3.0", "a restart starts from the saved answer");

        status.store(500, Ordering::SeqCst);
        check_release(&s.state).await;
        assert!(release(&s.state).is_some(), "a failed check keeps the release");

        status.store(404, Ordering::SeqCst);
        check_release(&s.state).await;
        assert!(release(&s.state).is_none(), "a 404 means there is no public release");
        assert!(s.get("/").await.text().contains("href=\"http://modhost.test/strata/\">Download Strata Modmanager"));
    }

    #[tokio::test]
    async fn add_button_only_for_communities_strata_installs_from() {
        let s = TestServer::new(
            |_| {},
            &[
                ("valheim/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[])),
                ("lethal-company/Team-Other-1.0.0.zip", package_zip("Other", "1.0.0", &[])),
                ("conan-exiles/Team-Other-1.0.0.zip", package_zip("Other", "1.0.0", &[])),
                ("v-rising/Team-Other-1.0.0.zip", package_zip("Other", "1.0.0", &[])),
                ("hades-ii/Team-Other-1.0.0.zip", package_zip("Other", "1.0.0", &[])),
            ],
        )
        .await;
        for c in ["lethal-company", "conan-exiles"] {
            let other = s.get(&format!("/c/{c}/")).await.text();
            assert!(!other.contains("strata://") && other.contains("Download Strata Modmanager"), "{other}");
        }
        for c in ["valheim", "v-rising", "hades-ii"] {
            let page = s.get(&format!("/c/{c}/")).await.text();
            assert!(
                page.contains(&format!("strata://add-source?url=http%3A%2F%2Fmodhost.test&amp;community={c}")),
                "{c}"
            );
        }
        let help = s.get("/strata/").await.text();
        for c in ["valheim", "v-rising", "hades-ii"] {
            assert!(help.contains(&format!("<code>{c}</code>")), "{help}");
        }
        assert!(!help.contains("<code>conan-exiles</code>"), "{help}");
        assert!(help.contains("href=\"https://github.com/MidnightsFX/Strata-ModManager/releases/latest\""), "{help}");

        let modpacks_only = TestServer::new(
            |c| {
                c.communities.push(crate::config::CommunityConfig {
                    identifier: "valheim".into(),
                    packages: Some(false),
                    ..Default::default()
                })
            },
            &[("valheim/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[]))],
        )
        .await;
        let home = modpacks_only.get("/").await.text();
        assert!(!home.contains("strata://add-source"), "no packages, so nothing to add: {home}");
        assert!(!modpacks_only.get("/c/valheim/modpacks/").await.text().contains("strata://add-source"));
    }
}
