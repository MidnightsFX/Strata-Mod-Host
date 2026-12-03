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

/// Games whose community id is known, so their art and name need no config.
const KNOWN: &[(&str, &str, u32)] = &[
    ("valheim", "Valheim", 892970),
    ("lethal-company", "Lethal Company", 1966720),
    ("risk-of-rain-2", "Risk of Rain 2", 632360),
    ("dyson-sphere-program", "Dyson Sphere Program", 1366540),
    ("h3vr", "Hot Dogs, Horseshoes & Hand Grenades", 450540),
    ("gtfo", "GTFO", 493520),
    ("content-warning", "Content Warning", 2881650),
    ("repo", "R.E.P.O.", 3241660),
    ("inscryption", "Inscryption", 1092790),
    ("rimworld", "RimWorld", 294100),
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
    let url = format!("{}/steam/apps/{app}/{}", state.endpoints.steam_cdn, kind.steam_file());
    let res = match state.http.get(&url).send().await {
        Ok(res) => res,
        Err(e) => {
            warn!("fetching the {} art of Steam app {app} failed: {e}", kind.as_str());
            return None;
        }
    };
    let status = res.status();
    let is_image = res.headers().get(header::CONTENT_TYPE).is_some_and(|v| v.as_bytes().starts_with(b"image/"));
    if !status.is_success() || !is_image {
        info!("Steam has no {} art for app {app} ({status})", kind.as_str());
        return None;
    }
    let bytes = match res.bytes().await {
        Ok(bytes) if bytes.len() <= MAX_BYTES => bytes,
        Ok(_) => {
            warn!("the {} art of Steam app {app} is larger than {MAX_BYTES} bytes", kind.as_str());
            return None;
        }
        Err(e) => {
            warn!("fetching the {} art of Steam app {app} failed: {e}", kind.as_str());
            return None;
        }
    };
    let saved = path(state, app, kind);
    let written = saved.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| write_atomic(&saved, &bytes));
    if let Err(e) = written {
        warn!(file = %saved.display(), "saving game art failed: {e}");
    }
    Some(bytes)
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

    use super::*;
    use crate::auth::Endpoints;
    use crate::testutil::*;

    /// Stands in for Steam's CDN: Valheim has a capsule but no hero image.
    async fn mock_cdn(hits: Arc<AtomicUsize>) -> String {
        let handler = move |Path((app, file)): Path<(u32, String)>| async move {
            hits.fetch_add(1, Ordering::SeqCst);
            if app == 892970 && file == "library_600x900.jpg" {
                ([(header::CONTENT_TYPE, "image/jpeg")], "capsule bytes").into_response()
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        };
        let app = Router::new().route("/steam/apps/{app}/{file}", get(handler));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        base
    }

    #[tokio::test]
    async fn art_is_fetched_once_and_served() {
        let hits = Arc::new(AtomicUsize::new(0));
        let cdn = mock_cdn(hits.clone()).await;
        let s = TestServer::with_endpoints(
            |c| {
                c.communities.push(crate::config::CommunityConfig {
                    identifier: "my-game".into(),
                    steam_app_id: Some(1234),
                    ..Default::default()
                })
            },
            &[
                ("valheim/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[])),
                ("my-game/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[])),
                ("unknown-game/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[])),
            ],
            Endpoints { steam_cdn: cdn, ..Endpoints::default() },
        )
        .await;
        assert!(!s.get("/").await.text().contains("/art/"), "no art before it is fetched");

        fetch_missing(&s.state).await;
        assert_eq!(hits.load(Ordering::SeqCst), 4, "two images each for Valheim and the configured app id");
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
        assert_eq!(hits.load(Ordering::SeqCst), 4, "fetched art is kept and failures wait before a retry");
        assert!(s.get("/c/valheim/").await.text().contains("Valheim"));
    }
}
