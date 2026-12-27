//! Game art for the community pages: Steam's library capsule (portrait) and hero (wide banner)
//! images. The server fetches each once and keeps it in the data folder, so visitors' browsers
//! never contact Steam.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::Bytes;
use tokio::time::MissedTickBehavior;
use tracing::{info, warn};

use crate::server::{AppState, lock, write_atomic};

/// Games whose community id is known, so their art and name need no config. Strata's games are in
/// [`crate::config::STRATA_GAMES`].
const KNOWN: &[(&str, &str, u32)] = &[
    ("lethal-company", "Lethal Company", 1966720),
    ("risk-of-rain-2", "Risk of Rain 2", 632360),
    ("dyson-sphere-program", "Dyson Sphere Program", 1366540),
    ("h3vr", "Hot Dogs, Horseshoes & Hand Grenades", 450540),
    ("gtfo", "GTFO", 493520),
    ("content-warning", "Content Warning", 2881650),
    ("repo", "R.E.P.O.", 3241660),
    ("inscryption", "Inscryption", 1092790),
    ("subnautica", "Subnautica", 264710),
];

const RETRY_AFTER: Duration = Duration::from_secs(6 * 3600);
const MAX_BYTES: usize = 4 << 20;

pub fn known(community: &str) -> Option<(&'static str, u32)> {
    KNOWN.iter().find(|(id, _, _)| *id == community).map(|&(_, name, app)| (name, app))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Capsule,
    Hero,
}

impl Kind {
    const ALL: [Kind; 2] = [Kind::Capsule, Kind::Hero];

    fn as_str(self) -> &'static str {
        match self {
            Kind::Capsule => "capsule",
            Kind::Hero => "hero",
        }
    }

    fn steam_file(self) -> &'static str {
        match self {
            Kind::Capsule => "library_600x900.jpg",
            Kind::Hero => "library_hero.jpg",
        }
    }

    /// The store's 1x capsule is half the classic size; its 2x matches it.
    fn store_assets(self) -> &'static [&'static str] {
        match self {
            Kind::Capsule => &["library_capsule_2x", "library_capsule"],
            Kind::Hero => &["library_hero"],
        }
    }
}

#[derive(Default)]
pub struct ArtCache {
    ready: HashMap<(u32, Kind), Bytes>,
    failed: HashMap<(u32, Kind), Instant>,
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/art/{app}/{file}", get(serve))
}

/// The art's URL once the server has it.
pub fn url(state: &AppState, app: Option<u32>, kind: Kind) -> Option<String> {
    let app = app?;
    lock(&state.art)
        .ready
        .contains_key(&(app, kind))
        .then(|| state.urls.path(&format!("/art/{app}/{}.jpg", kind.as_str())))
}

async fn serve(State(state): State<Arc<AppState>>, Path((app, file)): Path<(u32, String)>) -> Response {
    let kind = Kind::ALL.into_iter().find(|k| file.strip_suffix(".jpg") == Some(k.as_str()));
    let bytes = kind.and_then(|k| lock(&state.art).ready.get(&(app, k)).cloned());
    match bytes {
        Some(bytes) => {
            let headers = [(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "public, max-age=86400")];
            (headers, bytes).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn path(state: &AppState, app: u32, kind: Kind) -> PathBuf {
    state.config.data_dir.join("art").join(format!("{app}-{}.jpg", kind.as_str()))
}

/// Loads or fetches the art of every community that has a Steam app id. A failed fetch is
/// retried after a few hours.
pub async fn fetch_missing(state: &AppState) {
    let apps: HashSet<u32> = state.index().communities.iter().filter_map(|c| c.steam_app_id).collect();
    for app in apps {
        for kind in Kind::ALL {
            let skip = {
                let cache = lock(&state.art);
                cache.ready.contains_key(&(app, kind))
                    || cache.failed.get(&(app, kind)).is_some_and(|t| t.elapsed() < RETRY_AFTER)
            };
            if skip {
                continue;
            }
            let saved = path(state, app, kind);
            let bytes = match tokio::fs::read(&saved).await {
                Ok(bytes) => Some(Bytes::from(bytes)),
                Err(_) => download(state, app, kind).await,
            };
            let mut cache = lock(&state.art);
            match bytes {
                Some(bytes) => {
                    cache.failed.remove(&(app, kind));
                    cache.ready.insert((app, kind), bytes);
                }
                None => {
                    cache.failed.insert((app, kind), Instant::now());
                }
            }
        }
    }
}

async fn download(state: &AppState, app: u32, kind: Kind) -> Option<Bytes> {
    let classic = format!("{}/steam/apps/{app}/{}", state.endpoints.steam_cdn, kind.steam_file());
    let bytes = match fetch_image(state, &classic).await {
        Ok(bytes) => bytes,
        Err(classic_err) => {
            let fallback = match store_asset_url(state, app, kind).await {
                Ok(url) => fetch_image(state, &url).await,
                Err(e) => Err(e),
            };
            match fallback {
                Ok(bytes) => bytes,
                Err(e) => {
                    info!("Steam has no {} art for app {app} ({classic_err}; store assets: {e})", kind.as_str());
                    return None;
                }
            }
        }
    };
    let saved = path(state, app, kind);
    let written = saved.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| write_atomic(&saved, &bytes));
    if let Err(e) = written {
        warn!(file = %saved.display(), "saving game art failed: {e}");
    }
    Some(bytes)
}

async fn fetch_image(state: &AppState, url: &str) -> Result<Bytes, String> {
    let res = state.http.get(url).send().await.map_err(|e| e.to_string())?;
    let status = res.status();
    let is_image = res.headers().get(header::CONTENT_TYPE).is_some_and(|v| v.as_bytes().starts_with(b"image/"));
    if !status.is_success() || !is_image {
        return Err(status.to_string());
    }
    match res.bytes().await {
        Ok(bytes) if bytes.len() <= MAX_BYTES => Ok(bytes),
        Ok(_) => Err(format!("larger than {MAX_BYTES} bytes")),
        Err(e) => Err(e.to_string()),
    }
}

/// Newer apps keep their library art only under a hashed path, which Steam's store API names.
/// The API answers nothing without a country code.
async fn store_asset_url(state: &AppState, app: u32, kind: Kind) -> Result<String, String> {
    let input = serde_json::json!({
        "ids": [{ "appid": app }],
        "context": { "country_code": "US" },
        "data_request": { "include_assets": true },
    });
    let url = format!("{}/IStoreBrowseService/GetItems/v1/", state.endpoints.steam_api);
    let res = state.http.get(&url).query(&[("input_json", input.to_string())]).send().await;
    let body: serde_json::Value = match res.and_then(|r| r.error_for_status()) {
        Ok(res) => res.json().await.map_err(|e| e.to_string())?,
        Err(e) => return Err(e.to_string()),
    };
    let assets = &body["response"]["store_items"][0]["assets"];
    let format = assets["asset_url_format"].as_str();
    let file = kind.store_assets().iter().find_map(|key| assets[*key].as_str());
    match (format, file) {
        (Some(format), Some(file)) => {
            Ok(format!("{}/{}", state.endpoints.steam_store_assets, format.replace("${FILENAME}", file)))
        }
        _ => Err("not listed".into()),
    }
}

/// Picks up art for communities that appear while the server runs.
pub async fn run_fetches(state: Arc<AppState>) {
    let mut tick = tokio::time::interval(Duration::from_secs(state.config.rescan_interval_secs));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        fetch_missing(&state).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::extract::Query;

    use super::*;
    use crate::auth::Endpoints;
    use crate::testutil::*;

    #[derive(Default)]
    struct Hits {
        cdn: AtomicUsize,
        api: AtomicUsize,
        assets: AtomicUsize,
    }

    impl Hits {
        fn get(&self) -> [usize; 3] {
            [&self.cdn, &self.api, &self.assets].map(|n| n.load(Ordering::SeqCst))
        }
    }

    /// Stands in for Steam: Valheim has a capsule but no hero image at the classic path. Grounded 2
    /// has its hero there and its capsule only under the hashed path the store API names.
    async fn mock_steam(hits: Arc<Hits>) -> Endpoints {
        let h = hits.clone();
        let cdn = move |Path((app, file)): Path<(u32, String)>| async move {
            h.cdn.fetch_add(1, Ordering::SeqCst);
            match (app, file.as_str()) {
                (892970, "library_600x900.jpg") => {
                    ([(header::CONTENT_TYPE, "image/jpeg")], "capsule bytes").into_response()
                }
                (2661300, "library_hero.jpg") => ([(header::CONTENT_TYPE, "image/jpeg")], "hero bytes").into_response(),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        };
        let h = hits.clone();
        let api = move |Query(q): Query<HashMap<String, String>>| async move {
            h.api.fetch_add(1, Ordering::SeqCst);
            let input: serde_json::Value = serde_json::from_str(&q["input_json"]).unwrap();
            let app = input["ids"][0]["appid"].as_u64().unwrap();
            let listed =
                input["context"]["country_code"].is_string() && input["data_request"]["include_assets"] == true;
            let body = match (listed, app) {
                (false, _) => serde_json::json!({ "response": {} }),
                (true, 2661300) => serde_json::json!({ "response": { "store_items": [{ "appid": app, "assets": {
                    "asset_url_format": "steam/apps/2661300/${FILENAME}?t=1792539149",
                    "library_capsule": "64f074d1/library_capsule.jpg",
                    "library_capsule_2x": "64f074d1/library_capsule_2x.jpg",
                }}]}}),
                (true, _) => serde_json::json!({ "response": { "store_items": [{ "appid": 0, "success": 15 }] } }),
            };
            axum::Json(body)
        };
        let h = hits.clone();
        let assets = move |Path((app, hash, file)): Path<(u32, String, String)>| async move {
            h.assets.fetch_add(1, Ordering::SeqCst);
            if (app, hash.as_str(), file.as_str()) == (2661300, "64f074d1", "library_capsule_2x.jpg") {
                ([(header::CONTENT_TYPE, "image/jpeg")], "hashed capsule bytes").into_response()
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        };
        let app = Router::new()
            .route("/steam/apps/{app}/{file}", get(cdn))
            .route("/IStoreBrowseService/GetItems/v1/", get(api))
            .route("/store_item_assets/steam/apps/{app}/{hash}/{file}", get(assets));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Endpoints {
            steam_cdn: base.clone(),
            steam_api: base.clone(),
            steam_store_assets: format!("{base}/store_item_assets"),
            ..Endpoints::default()
        }
    }

    async fn server_with_app(endpoints: Endpoints, community: &str, app: u32, extra: &[&str]) -> TestServer {
        let zips: Vec<_> = [community]
            .iter()
            .chain(extra)
            .map(|c| (format!("{c}/Team-Mod-1.0.0.zip"), package_zip("Mod", "1.0.0", &[])))
            .collect();
        let zips: Vec<_> = zips.iter().map(|(p, z)| (p.as_str(), z.clone())).collect();
        TestServer::with_endpoints(
            |c| {
                c.communities.push(crate::config::CommunityConfig {
                    identifier: community.into(),
                    steam_app_id: Some(app),
                    ..Default::default()
                })
            },
            &zips,
            endpoints,
        )
        .await
    }

    #[tokio::test]
    async fn art_is_fetched_once_and_served() {
        let hits = Arc::new(Hits::default());
        let s = server_with_app(mock_steam(hits.clone()).await, "my-game", 1234, &["valheim", "unknown-game"]).await;
        assert!(!s.get("/").await.text().contains("/art/"), "no art before it is fetched");

        fetch_missing(&s.state).await;
        assert_eq!(
            hits.get(),
            [4, 3, 0],
            "two images each for Valheim and the configured app id, the store asked for each miss"
        );
        let home = s.get("/").await.text();
        assert!(home.contains("src=\"http://modhost.test/art/892970/capsule.jpg\""), "{home}");
        assert!(!home.contains("/art/1234/"));
        let art = s.get("/art/892970/capsule.jpg").await;
        assert_eq!(art.headers[header::CONTENT_TYPE], "image/jpeg");
        assert_eq!(art.text(), "capsule bytes");
        assert_eq!(s.get("/art/892970/hero.jpg").await.status, StatusCode::NOT_FOUND);
        assert_eq!(s.get("/art/892970/other.jpg").await.status, StatusCode::NOT_FOUND);
        assert!(s.data().join("art/892970-capsule.jpg").is_file());

        fetch_missing(&s.state).await;
        assert_eq!(hits.get(), [4, 3, 0], "fetched art is kept and failures wait before a retry");
        assert!(s.get("/c/valheim/").await.text().contains("Valheim"));
    }

    #[tokio::test]
    async fn art_missing_at_the_classic_path_comes_from_store_assets() {
        let hits = Arc::new(Hits::default());
        let s = server_with_app(mock_steam(hits.clone()).await, "new-game", 2661300, &[]).await;

        fetch_missing(&s.state).await;
        assert_eq!(hits.get(), [2, 1, 1], "the store is asked only for the capsule, which the classic path lacks");
        assert_eq!(s.get("/art/2661300/capsule.jpg").await.text(), "hashed capsule bytes");
        assert_eq!(s.get("/art/2661300/hero.jpg").await.text(), "hero bytes");
        assert!(s.get("/").await.text().contains("src=\"http://modhost.test/art/2661300/capsule.jpg\""));
        assert!(s.data().join("art/2661300-capsule.jpg").is_file());

        fetch_missing(&s.state).await;
        assert_eq!(hits.get(), [2, 1, 1], "art from the store is kept like any other");
    }
}
