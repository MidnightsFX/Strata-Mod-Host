use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Redirect, Response};
use tokio::time::MissedTickBehavior;
use tracing::{error, warn};

use crate::auth::{AuthStart, Endpoints, MaybeViewer, RateLimiter};
use crate::config::Config;
use crate::db::Db;
use crate::email::Mailer;
use crate::index::{Index, Scanner, download_key};
use crate::urls::Urls;
use crate::{
    account, admin, app_auth, art, auth, likes, modpack_pages, modpacks, pages, part_uploads, strata, upload, v1, v2,
};

pub struct AppState {
    pub config: Arc<Config>,
    pub urls: Urls,
    index: RwLock<Arc<Index>>,
    scanner: Arc<Mutex<Scanner>>,
    downloads: Mutex<Downloads>,
    /// Publishes run one at a time, so two uploads of one version cannot both pass the exists check.
    pub publish_lock: tokio::sync::Mutex<()>,
    pub part_uploads: Mutex<part_uploads::PartUploads>,
    pub db: Db,
    pub mailer: Mailer,
    pub http: reqwest::Client,
    pub endpoints: Endpoints,
    pub limiter: RateLimiter,
    pub auth_starts: Mutex<HashMap<String, AuthStart>>,
    pub app_codes: Mutex<app_auth::AppCodes>,
    pub strata: Mutex<strata::ReleaseCache>,
    pub art: Mutex<art::ArtCache>,
}

/// What talks to the outside world; tests swap in a mail catcher and local provider endpoints.
pub struct Services {
    pub mailer: Mailer,
    pub endpoints: Endpoints,
}

#[derive(Default)]
struct Downloads {
    counts: HashMap<String, u64>,
    generation: u64,
    saved_generation: u64,
}

impl AppState {
    pub fn new(config: Config) -> Result<Arc<AppState>, String> {
        let mailer = Mailer::from_config(&config)?;
        AppState::with_services(config, Services { mailer, endpoints: Endpoints::default() })
    }

    pub fn with_services(config: Config, services: Services) -> Result<Arc<AppState>, String> {
        for dir in [&config.packages_dir, &config.data_dir] {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        part_uploads::reset_dir(&config.data_dir)
            .map_err(|e| format!("{}: {e}", part_uploads::dir(&config.data_dir).display()))?;
        let counts = load_downloads(&downloads_path(&config))?;
        let db = Db::open(&config.data_dir.join("strata-mod-host.db"))?;
        let http = reqwest::Client::builder()
            .user_agent(concat!("strata-mod-host/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| format!("setting up the HTTP client: {e}"))?;
        let config = Arc::new(config);
        let urls = Urls::new(&config.public_url);
        Ok(Arc::new(AppState {
            scanner: Arc::new(Mutex::new(Scanner::new(config.clone(), urls.clone()))),
            index: RwLock::new(Arc::new(Index::empty())),
            downloads: Mutex::new(Downloads { counts, ..Default::default() }),
            publish_lock: tokio::sync::Mutex::new(()),
            part_uploads: Mutex::new(HashMap::new()),
            db,
            mailer: services.mailer,
            http,
            endpoints: services.endpoints,
            limiter: RateLimiter::default(),
            auth_starts: Mutex::new(HashMap::new()),
            app_codes: Mutex::new(HashMap::new()),
            strata: Mutex::new(strata::load_cache(&config)),
            art: Mutex::new(art::ArtCache::default()),
            config,
            urls,
        }))
    }

    pub fn index(&self) -> Arc<Index> {
        self.index.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub async fn rescan(&self) {
        let scanner = self.scanner.clone();
        let (counts, generation) = {
            let d = lock(&self.downloads);
            (d.counts.clone(), d.generation)
        };
        let likes = self.db.all_like_counts().unwrap_or_else(|e| {
            error!("reading like counts failed: {e}");
            HashMap::new()
        });
        match tokio::task::spawn_blocking(move || lock(&scanner).scan(&counts, generation, likes)).await {
            Ok(Some(index)) => *self.index.write().unwrap_or_else(|e| e.into_inner()) = index,
            Ok(None) => {}
            Err(e) => error!("rebuilding the index failed: {e}"),
        }
    }

    pub fn count_download(&self, community: &str, full_name: &str) {
        let mut d = lock(&self.downloads);
        *d.counts.entry(download_key(community, full_name)).or_default() += 1;
        d.generation += 1;
    }

    pub fn save_downloads(&self) {
        let (counts, generation) = {
            let d = lock(&self.downloads);
            if d.generation == d.saved_generation {
                return;
            }
            (d.counts.clone(), d.generation)
        };
        let path = downloads_path(&self.config);
        let json = serde_json::to_vec_pretty(&counts).expect("counts serialize");
        match write_atomic(&path, &json) {
            Ok(()) => lock(&self.downloads).saved_generation = generation,
            Err(e) => warn!(file = %path.display(), "saving download counts failed: {e}"),
        }
    }
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn downloads_path(config: &Config) -> PathBuf {
    config.data_dir.join("downloads.json")
}

fn load_downloads(path: &Path) -> Result<HashMap<String, u64>, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Writes through a temporary file in the same folder, so readers never see half a file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut temp = tempfile::Builder::new().prefix(".strata-mod-host-").suffix(".tmp").tempfile_in(dir)?;
    temp.write_all(bytes)?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .merge(pages::routes())
        .merge(v1::routes())
        .merge(v2::routes())
        .merge(likes::routes())
        .merge(modpacks::routes())
        .merge(modpack_pages::routes())
        .merge(app_auth::routes())
        .merge(auth::routes())
        .merge(account::routes())
        .merge(admin::routes())
        .merge(upload::routes())
        .merge(part_uploads::routes())
        .merge(strata::routes())
        .merge(art::routes())
        .fallback(fallback)
        .with_state(state)
}

/// Listing URLs end in `/`, and Django-served listings redirect the slashless form; so does this server.
async fn fallback(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    method: Method,
    uri: Uri,
) -> Response {
    let path = uri.path();
    let api = path.starts_with("/api/");
    // `//host` or `/\host` would become a redirect to another site.
    let safe = !path.starts_with("//") && !path.contains('\\');
    if (method == Method::GET || method == Method::HEAD) && !path.ends_with('/') && !api && safe {
        let target = match uri.query() {
            Some(q) => format!("{path}/?{q}"),
            None => format!("{path}/"),
        };
        return Redirect::permanent(&target).into_response();
    }
    if api {
        return v2::ApiError::new(StatusCode::NOT_FOUND, "no such endpoint").into_response();
    }
    pages::not_found(&state, viewer.as_ref(), "There is no page here.")
}

pub async fn run_rescans(state: Arc<AppState>) {
    let mut tick = tokio::time::interval(Duration::from_secs(state.config.rescan_interval_secs));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    tick.tick().await;
    loop {
        tick.tick().await;
        state.rescan().await;
        state.save_downloads();
        part_uploads::drop_idle(&state);
        if let Err(e) = state.db.purge_expired() {
            warn!("removing expired sessions and links failed: {e}");
        }
    }
}
