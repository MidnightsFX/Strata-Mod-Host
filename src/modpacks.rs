//! Modpacks: numbered revisions of a list of mods (on this server, Thunderstore, Hexium, another server with
//! Thunderstore's API, or Nexus Mods, each at an exact version) and of config files. Strata subscribes a profile to
//! one and applies each new revision, removals included; an author's Strata pushes a revision whenever their
//! profile changes. Config files are stored once by their sha256 (`<data_dir>/blobs/`), so a push uploads only the
//! files that changed and a subscriber downloads only those.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::account::is_team_name;
use crate::config::Config;
use crate::db::{Modpack, ModpackSort, NewRevision, PushError, Revision};
use crate::index::{api_date, sha256_hex};
use crate::manifest::is_name;
use crate::publish::{Uploader, authenticate};
use crate::server::{AppState, write_atomic};
use crate::urls::Urls;
use crate::v2::{ApiError, find_community};

pub const FORMAT: u32 = 1;
/// Sources a definition names without describing them.
pub const RESERVED_SOURCES: &[&str] = &["thunderstore", "hexium", "nexus"];
pub const CONFIG_DIR: &str = "BepInEx/config/";
/// The files Strata's config page lists. Anything else under the config folder (caches, per-character data) is
/// not shared.
const CONFIG_EXTENSIONS: &[&str] = &["cfg", "yml", "yaml", "json", "txt", "ini"];
const MAX_MODS: usize = 1000;
const MAX_FILES: usize = 2000;
pub const MAX_FILE: usize = 8 << 20;
const MAX_TOTAL: u64 = 64 << 20;
/// Thunderstore's limit for a package description.
const MAX_DESCRIPTION: usize = 250;
const MAX_CHANGELOG: usize = 10_000;
const MAX_PER_PAGE: usize = 100;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub format: u32,
    pub community: String,
    #[serde(default)]
    pub sources: Vec<Source>,
    pub mods: Vec<ModRef>,
    #[serde(default)]
    pub config: Vec<ConfigFile>,
}

/// A mod source other than the reserved ones. Its id is only a name inside this definition; subscribers recognise
/// the source by `listing_url`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub listing_url: String,
    pub api_base: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModRef {
    pub source: String,
    /// `Owner-Name`; for Nexus Mods, the folder the mod is installed in.
    pub name: String,
    pub version: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mod_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<u64>,
}

impl ModRef {
    pub fn is_nexus(&self) -> bool {
        self.source == "nexus"
    }

    /// What identifies the mod across revisions: its name, or a Nexus mod's id (its folder name can change).
    pub fn key(&self) -> String {
        match self.mod_id {
            Some(id) if self.is_nexus() => format!("nexus:{id}"),
            _ => self.name.to_lowercase(),
        }
    }

    pub fn label(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    /// Relative to the profile, with `/`, under `BepInEx/config/`.
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

pub fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn is_modpack_name(s: &str) -> bool {
    s.len() <= 64 && is_name(s)
}

fn plain_text(s: &str, max: usize) -> bool {
    !s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
}

/// https anywhere; plain http only for this server itself or one on the publisher's machine.
fn url_allowed(url: &str, own_origin: &str) -> bool {
    if url.len() > 500 || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().map(|h| format!("[{h}]")).unwrap_or_default(),
        None => authority.split(':').next().unwrap_or("").to_string(),
    };
    let same_site = url == own_origin || url.strip_prefix(own_origin).is_some_and(|r| r.starts_with('/'));
    match scheme {
        "https" => true,
        "http" => same_site || matches!(host.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "[::1]"),
        _ => false,
    }
}

fn config_path_ok(path: &str) -> bool {
    let Some(rest) = path.strip_prefix(CONFIG_DIR) else { return false };
    let extension_ok =
        rest.rsplit_once('.').is_some_and(|(_, ext)| CONFIG_EXTENSIONS.iter().any(|x| ext.eq_ignore_ascii_case(x)));
    path.len() <= 260
        && extension_ok
        && !path.chars().any(|c| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        && rest.split('/').all(|part| !part.is_empty() && part != "." && part != ".." && !part.ends_with([' ', '.']))
}

/// Checks a definition before it is stored. Strata checks the same before it applies one.
pub fn validate(d: &Definition, community: &str, own_origin: &str) -> Result<(), String> {
    if d.format != FORMAT {
        return Err(format!("format {} is not understood; this server reads format {FORMAT}", d.format));
    }
    if d.community != community {
        return Err(format!("the definition is for {:?}, not {community:?}", d.community));
    }
    let mut source_ids = HashSet::new();
    for s in &d.sources {
        let id_ok = !s.id.is_empty()
            && s.id.len() <= 64
            && s.id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !id_ok || RESERVED_SOURCES.contains(&s.id.as_str()) || s.id == "local" {
            return Err(format!("{:?} cannot be a source id", s.id));
        }
        if !source_ids.insert(s.id.as_str()) {
            return Err(format!("the source {:?} is listed twice", s.id));
        }
        if !plain_text(&s.name, 100) {
            return Err(format!("the source {:?} needs a name of at most 100 characters", s.id));
        }
        for url in [&s.listing_url, &s.api_base] {
            if !url_allowed(url, own_origin) {
                return Err(format!("{url:?} is not an https address (plain http only on the same machine)"));
            }
        }
    }
    if d.mods.len() > MAX_MODS {
        return Err(format!("a modpack holds at most {MAX_MODS} mods"));
    }
    let mut keys = HashSet::new();
    for m in &d.mods {
        let known = RESERVED_SOURCES.contains(&m.source.as_str()) || source_ids.contains(m.source.as_str());
        if !known {
            return Err(format!("{} comes from {:?}, which the definition does not list", m.name, m.source));
        }
        if m.is_nexus() {
            if m.mod_id.is_none() || m.file_id.is_none() {
                return Err(format!("the Nexus mod {} needs its mod_id and file_id", m.name));
            }
            if !plain_text(&m.name, 128) || m.name.contains(['/', '\\']) {
                return Err(format!("{:?} is not a usable folder name", m.name));
            }
        } else {
            if m.mod_id.is_some() || m.file_id.is_some() {
                return Err(format!("{}: mod_id and file_id are for Nexus mods only", m.name));
            }
            let parts = m.name.rsplit_once('-');
            if !parts.is_some_and(|(owner, name)| is_name(owner) && is_name(name)) {
                return Err(format!("{:?} is not an Owner-Name package name", m.name));
            }
        }
        if !plain_text(&m.version, 32) {
            return Err(format!("{}: the version must be 1 to 32 characters", m.name));
        }
        if m.display_name.as_deref().is_some_and(|n| !plain_text(n, 128)) {
            return Err(format!("{}: the display name must be 1 to 128 characters", m.name));
        }
        if !keys.insert(m.key()) {
            return Err(format!("{} is listed twice", m.name));
        }
    }
    if d.config.len() > MAX_FILES {
        return Err(format!("a modpack holds at most {MAX_FILES} config files"));
    }
    let mut paths = HashSet::new();
    let mut total = 0;
    for f in &d.config {
        if !config_path_ok(&f.path) {
            return Err(format!(
                "{:?} is not a config file path (under {CONFIG_DIR}, with `/`, ending in .{})",
                f.path,
                CONFIG_EXTENSIONS.join(", .")
            ));
        }
        if !paths.insert(f.path.to_lowercase()) {
            return Err(format!("{} is listed twice", f.path));
        }
        if !is_sha256(&f.sha256) {
            return Err(format!("{}: sha256 must be 64 lowercase hex digits", f.path));
        }
        if f.size > MAX_FILE as u64 {
            return Err(format!("{} is larger than {} MiB", f.path, MAX_FILE >> 20));
        }
        total += f.size;
    }
    if total > MAX_TOTAL {
        return Err(format!("the config files add up to more than {} MiB", MAX_TOTAL >> 20));
    }
    Ok(())
}

/// What changed from one revision to the next.
#[derive(Debug, Default)]
pub struct Diff<'a> {
    pub added: Vec<&'a ModRef>,
    pub removed: Vec<&'a ModRef>,
    pub updated: Vec<(&'a ModRef, &'a ModRef)>,
    pub switched_on: Vec<&'a ModRef>,
    pub switched_off: Vec<&'a ModRef>,
    pub files_added: Vec<&'a str>,
    pub files_removed: Vec<&'a str>,
    pub files_changed: Vec<&'a str>,
}

impl Diff<'_> {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.updated.is_empty()
            && self.switched_on.is_empty()
            && self.switched_off.is_empty()
            && self.files_added.is_empty()
            && self.files_removed.is_empty()
            && self.files_changed.is_empty()
    }
}

pub fn diff<'a>(old: &'a Definition, new: &'a Definition) -> Diff<'a> {
    let mut d = Diff::default();
    for m in &new.mods {
        match old.mods.iter().find(|o| o.key() == m.key()) {
            None => d.added.push(m),
            Some(o) if o.version != m.version || o.file_id != m.file_id => d.updated.push((o, m)),
            Some(o) if o.enabled != m.enabled => {
                if m.enabled {
                    d.switched_on.push(m)
                } else {
                    d.switched_off.push(m)
                }
            }
            Some(_) => {}
        }
    }
    d.removed = old.mods.iter().filter(|o| !new.mods.iter().any(|m| m.key() == o.key())).collect();
    for f in &new.config {
        match old.config.iter().find(|o| o.path.eq_ignore_ascii_case(&f.path)) {
            None => d.files_added.push(&f.path),
            Some(o) if o.sha256 != f.sha256 => d.files_changed.push(&f.path),
            Some(_) => {}
        }
    }
    d.files_removed = old
        .config
        .iter()
        .filter(|o| !new.config.iter().any(|f| f.path.eq_ignore_ascii_case(&o.path)))
        .map(|o| o.path.as_str())
        .collect();
    d
}

pub fn blob_path(config: &Config, sha: &str) -> PathBuf {
    config.data_dir.join("blobs").join(&sha[..2]).join(sha)
}

/// Removes stored settings files no revision names. A push uploads its files before it names them, so only files
/// older than `min_age` go.
pub fn remove_unused_blobs(state: &AppState, min_age: Duration) -> Result<usize, String> {
    let mut used = HashSet::new();
    for json in state.db.all_definitions().map_err(|e| e.to_string())? {
        let d: Definition = serde_json::from_str(&json).map_err(|e| format!("a stored definition: {e}"))?;
        used.extend(d.config.into_iter().map(|f| f.sha256));
    }
    let mut removed = 0;
    let Ok(folders) = std::fs::read_dir(state.config.data_dir.join("blobs")) else { return Ok(0) };
    for file in folders.flatten().filter_map(|d| std::fs::read_dir(d.path()).ok()).flatten().flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        let old = file.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default() >= min_age);
        if is_sha256(&name) && !used.contains(&name) && old && std::fs::remove_file(file.path()).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

pub async fn run_cleanups(state: Arc<AppState>) {
    let mut tick = tokio::time::interval(Duration::from_secs(3600));
    loop {
        tick.tick().await;
        let s = state.clone();
        match tokio::task::spawn_blocking(move || remove_unused_blobs(&s, Duration::from_secs(86400))).await {
            Ok(Ok(0)) => {}
            Ok(Ok(n)) => tracing::info!("removed {n} settings files no modpack uses"),
            Ok(Err(e)) => tracing::warn!("removing unused modpack files failed: {e}"),
            Err(e) => tracing::warn!("removing unused modpack files failed: {e}"),
        }
    }
}

pub fn routes() -> Router<Arc<AppState>> {
    let pack = "/api/v2/communities/{c}/modpacks/{owner}/{name}";
    Router::new()
        .route("/api/v2/communities/{c}/modpacks", get(list))
        .route(pack, get(summary))
        .route(&format!("{pack}/revisions"), get(revisions).post(push))
        .route(&format!("{pack}/revisions/{{revision}}"), get(revision))
        .route("/api/v2/blobs/{sha}", get(blob).put(put_blob).layer(DefaultBodyLimit::max(MAX_FILE)))
}

fn date(t: i64) -> String {
    api_date(DateTime::from_timestamp(t, 0).unwrap_or_default())
}

#[derive(Serialize)]
struct ModpackOut<'a> {
    community: &'a str,
    owner: &'a str,
    name: &'a str,
    description: &'a str,
    date_created: String,
    date_updated: String,
    latest_revision: i64,
    page_url: String,
    revisions_url: String,
}

fn modpack_out<'a>(urls: &Urls, p: &'a Modpack) -> ModpackOut<'a> {
    ModpackOut {
        community: &p.community,
        owner: &p.owner,
        name: &p.name,
        description: &p.description,
        date_created: date(p.created),
        date_updated: date(p.updated),
        latest_revision: p.latest,
        page_url: urls.modpack_page(&p.community, &p.owner, &p.name),
        revisions_url: urls.modpack_revisions(&p.community, &p.owner, &p.name),
    }
}

#[derive(Serialize)]
struct RevisionMeta<'a> {
    revision: i64,
    date_created: String,
    created_by: &'a str,
    changelog: &'a str,
}

fn revision_meta(r: &Revision) -> RevisionMeta<'_> {
    RevisionMeta {
        revision: r.revision,
        date_created: date(r.created),
        created_by: &r.created_by,
        changelog: &r.changelog,
    }
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    q: String,
    sort: Option<String>,
    page: Option<usize>,
    per_page: Option<usize>,
}

fn sort_of(s: Option<&str>) -> Result<ModpackSort, ApiError> {
    match s.unwrap_or("updated") {
        "updated" => Ok(ModpackSort::Updated),
        "created" => Ok(ModpackSort::Created),
        "name" => Ok(ModpackSort::Name),
        other => Err(ApiError::bad_request(format!("sort {other:?} is not one of updated, created, name"))),
    }
}

fn paging(page: Option<usize>, per_page: Option<usize>) -> (usize, usize) {
    (page.unwrap_or(1).max(1), per_page.unwrap_or(50).clamp(1, MAX_PER_PAGE))
}

async fn list(
    State(state): State<Arc<AppState>>,
    Path(c): Path<String>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(query) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    find_community(&state.index(), &c)?;
    let sort = sort_of(query.sort.as_deref())?;
    let (page, per_page) = paging(query.page, query.per_page);
    let (total, packs) =
        state.db.modpacks(&c, query.q.trim(), sort, (page - 1) * per_page, per_page).map_err(ApiError::internal)?;
    Ok(Json(json!({
        "community": c,
        "total": total,
        "page": page,
        "per_page": per_page,
        "modpacks": packs.iter().map(|p| modpack_out(&state.urls, p)).collect::<Vec<_>>(),
    }))
    .into_response())
}

pub fn find_modpack(state: &AppState, c: &str, owner: &str, name: &str) -> Result<Modpack, ApiError> {
    find_community(&state.index(), c)?;
    state
        .db
        .modpack(c, owner, name)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found(format!("{c} has no modpack {owner}/{name}")))
}

/// What a subscriber polls: small, and enough to tell whether there is a new revision.
async fn summary(
    State(state): State<Arc<AppState>>,
    Path((c, owner, name)): Path<(String, String, String)>,
) -> Result<Response, ApiError> {
    let pack = find_modpack(&state, &c, &owner, &name)?;
    let latest = state.db.revision(pack.id, pack.latest).map_err(ApiError::internal)?;
    let mut out = serde_json::to_value(modpack_out(&state.urls, &pack)).map_err(ApiError::internal)?;
    out["latest"] = serde_json::to_value(latest.as_ref().map(revision_meta)).map_err(ApiError::internal)?;
    Ok(Json(out).into_response())
}

#[derive(Deserialize)]
struct PageQuery {
    page: Option<usize>,
    per_page: Option<usize>,
}

async fn revisions(
    State(state): State<Arc<AppState>>,
    Path((c, owner, name)): Path<(String, String, String)>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(query) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let pack = find_modpack(&state, &c, &owner, &name)?;
    let (page, per_page) = paging(query.page, query.per_page);
    let list = state.db.revisions(pack.id, (page - 1) * per_page, per_page).map_err(ApiError::internal)?;
    Ok(Json(json!({ "total": pack.latest, "revisions": list.iter().map(revision_meta).collect::<Vec<_>>() }))
        .into_response())
}

async fn revision(
    State(state): State<Arc<AppState>>,
    Path((c, owner, name, revision)): Path<(String, String, String, String)>,
) -> Result<Response, ApiError> {
    let pack = find_modpack(&state, &c, &owner, &name)?;
    let wanted = revision.parse::<i64>().map_err(|_| ApiError::bad_request("the revision is a number"))?;
    let r = state
        .db
        .revision(pack.id, wanted)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found(format!("{owner}/{name} has no revision {wanted}")))?;
    let definition: serde_json::Value = serde_json::from_str(&r.definition).map_err(ApiError::internal)?;
    let mut out = serde_json::to_value(revision_meta(&r)).map_err(ApiError::internal)?;
    out["community"] = json!(pack.community);
    out["owner"] = json!(pack.owner);
    out["name"] = json!(pack.name);
    out["definition"] = definition;
    Ok(Json(out).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PushBody {
    base_revision: Option<i64>,
    definition: Definition,
    #[serde(default)]
    changelog: String,
    description: Option<String>,
}

fn json_status(status: StatusCode, body: serde_json::Value) -> Response {
    (status, Json(body)).into_response()
}

/// `POST …/revisions`: stores the next revision, or creates the modpack with revision 1 when `base_revision` is null.
/// Answers 422 with the config files the server lacks (upload them to `/api/v2/blobs/{sha256}`, then push again),
/// and 409 with the latest revision when someone pushed since `base_revision`.
async fn push(
    State(state): State<Arc<AppState>>,
    Path((c, owner, name)): Path<(String, String, String)>,
    headers: HeaderMap,
    body: Result<Json<PushBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let uploader = authenticate(&state, &headers, true)?;
    let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
    find_community(&state.index(), &c)?;
    if !is_team_name(&owner) || !is_modpack_name(&name) {
        return Err(ApiError::bad_request("owner and name use letters, digits and _ (at most 64)"));
    }
    if !uploader.may_publish(&owner) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, uploader.refusal(&owner)));
    }
    validate(&body.definition, &c, state.urls.origin()).map_err(ApiError::bad_request)?;
    let description = body.description.as_deref().map(str::trim);
    if description.is_some_and(|d| d.chars().count() > MAX_DESCRIPTION || d.chars().any(|c| c.is_control())) {
        return Err(ApiError::bad_request(format!(
            "the description is one line of at most {MAX_DESCRIPTION} characters"
        )));
    }
    if body.changelog.chars().count() > MAX_CHANGELOG {
        return Err(ApiError::bad_request(format!("the changelog is at most {MAX_CHANGELOG} characters")));
    }

    let mut missing: Vec<&str> = body
        .definition
        .config
        .iter()
        .map(|f| f.sha256.as_str())
        .filter(|sha| !blob_path(&state.config, sha).is_file())
        .collect();
    missing.sort_unstable();
    missing.dedup();
    if !missing.is_empty() {
        return Ok(json_status(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error": "upload these config files first", "missing": missing}),
        ));
    }

    let definition = serde_json::to_string(&body.definition).map_err(ApiError::internal)?;
    let created_by = uploader.label();
    let pushed = state.db.push_revision(&NewRevision {
        community: &c,
        owner: &owner,
        name: &name,
        base: body.base_revision,
        definition: &definition,
        changelog: body.changelog.trim(),
        description,
        created_by: &created_by,
    });
    match pushed {
        Ok(revision) => {
            tracing::info!(uploader = %created_by, community = %c, "pushed modpack {owner}/{name} revision {revision}");
            Ok(json_status(
                StatusCode::CREATED,
                json!({"revision": revision, "page_url": state.urls.modpack_page(&c, &owner, &name)}),
            ))
        }
        Err(PushError::Stale(latest)) => Ok(json_status(
            StatusCode::CONFLICT,
            json!({"error": format!("revision {latest} was pushed since revision {}", body.base_revision.unwrap_or(0)), "latest": latest}),
        )),
        Err(PushError::Exists(latest)) => Ok(json_status(
            StatusCode::CONFLICT,
            json!({"error": format!("{owner}/{name} exists already"), "latest": latest}),
        )),
        Err(PushError::Missing) => Err(ApiError::not_found(format!("{c} has no modpack {owner}/{name}"))),
        Err(PushError::Db(e)) => Err(ApiError::internal(e)),
    }
}

async fn blob(State(state): State<Arc<AppState>>, Path(sha): Path<String>) -> Result<Response, ApiError> {
    if !is_sha256(&sha) {
        return Err(ApiError::bad_request("a blob is named by its sha256: 64 lowercase hex digits"));
    }
    match tokio::fs::read(blob_path(&state.config, &sha)).await {
        Ok(bytes) => Ok((
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            ],
            bytes,
        )
            .into_response()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(ApiError::not_found("no such file")),
        Err(e) => Err(ApiError::internal(e)),
    }
}

/// `PUT /api/v2/blobs/{sha256}`: stores a config file a push is going to name. The name must be the body's sha256.
async fn put_blob(
    State(state): State<Arc<AppState>>,
    Path(sha): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let uploader = authenticate(&state, &headers, true)?;
    if matches!(&uploader, Uploader::User { teams, .. } if teams.is_empty()) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "join a team before uploading"));
    }
    if !is_sha256(&sha) {
        return Err(ApiError::bad_request("a blob is named by its sha256: 64 lowercase hex digits"));
    }
    let bytes = body.map_err(|e| ApiError::new(e.status(), e.body_text()))?;
    if sha256_hex(&bytes) != sha {
        return Err(ApiError::bad_request(format!("the body's sha256 is not {sha}")));
    }
    let path = blob_path(&state.config, &sha);
    if path.is_file() {
        return Ok(StatusCode::OK.into_response());
    }
    let dir = path.parent().expect("blob paths have a folder").to_path_buf();
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir)?;
        write_atomic(&path, &bytes)
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::internal)?;
    Ok(StatusCode::CREATED.into_response())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::auth::hash_secret;
    use crate::config::Publisher;
    use crate::db::{TokenScope, UserState};
    use crate::testutil::*;
    use axum::body::Body;
    use axum::extract::Request;
    use serde_json::Value;

    pub const TOKEN: &str = "token-for-team-0001";
    const ANY: &str = "token-for-anyone-01";
    const PACK: &str = "/api/v2/communities/valheim/modpacks/Team/Pack";

    pub async fn server() -> TestServer {
        TestServer::new(
            |c| {
                c.publishers = vec![
                    Publisher { name: "team".into(), token: TOKEN.into(), owners: vec!["Team".into()] },
                    Publisher { name: "admin".into(), token: ANY.into(), owners: vec!["*".into()] },
                ];
            },
            &[("valheim/Team-Old-1.0.0.zip", package_zip("Old", "1.0.0", &[]))],
        )
        .await
    }

    pub fn definition(mods: Value, config: Value) -> Value {
        json!({"format": 1, "community": "valheim", "sources": [], "mods": mods, "config": config})
    }

    pub fn thunderstore(name: &str, version: &str) -> Value {
        json!({"source": "thunderstore", "name": name, "version": version, "enabled": true})
    }

    pub fn file(path: &str, bytes: &[u8]) -> Value {
        json!({"path": path, "sha256": sha256_hex(bytes), "size": bytes.len()})
    }

    pub async fn push_as(s: &TestServer, uri: &str, token: &str, body: Value) -> TestResponse {
        let req = Request::post(format!("{uri}/revisions"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        s.send(req).await
    }

    pub async fn push(s: &TestServer, base: Option<i64>, definition: Value) -> TestResponse {
        push_as(s, PACK, TOKEN, json!({"base_revision": base, "definition": definition, "changelog": "notes"})).await
    }

    pub async fn put_blob(s: &TestServer, token: &str, sha: &str, bytes: Vec<u8>) -> TestResponse {
        let req = Request::put(format!("/api/v2/blobs/{sha}"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::from(bytes))
            .unwrap();
        s.send(req).await
    }

    #[tokio::test]
    async fn pushes_create_then_follow_their_base() {
        let s = server().await;
        let v1 = definition(json!([thunderstore("Team-Old", "1.0.0")]), json!([]));
        let first = push(&s, None, v1.clone()).await;
        assert_eq!(first.status, StatusCode::CREATED, "{}", first.text());
        assert_eq!(first.json()["revision"], 1);
        assert_eq!(first.json()["page_url"], "http://modhost.test/c/valheim/modpacks/Team/Pack/");

        let again = push(&s, None, v1.clone()).await;
        assert_eq!((again.status, again.json()["latest"].clone()), (StatusCode::CONFLICT, json!(1)));
        let v2 = definition(json!([thunderstore("Team-Old", "1.0.0"), thunderstore("Other-Mod", "2.0.0")]), json!([]));
        assert_eq!(push(&s, Some(1), v2.clone()).await.json()["revision"], 2);
        let stale = push(&s, Some(1), v1.clone()).await;
        assert_eq!((stale.status, stale.json()["latest"].clone()), (StatusCode::CONFLICT, json!(2)));
        assert!(stale.json()["error"].as_str().unwrap().contains("revision 2 was pushed"));

        let gone = push_as(
            &s,
            "/api/v2/communities/valheim/modpacks/Team/Gone",
            TOKEN,
            json!({"base_revision": 3, "definition": v1}),
        )
        .await;
        assert_eq!(gone.status, StatusCode::NOT_FOUND);

        let summary = s.get(PACK).await.json();
        assert_eq!(summary["latest_revision"], 2);
        assert_eq!(summary["latest"]["created_by"], "publisher team");
        assert_eq!(summary["latest"]["changelog"], "notes");
        let r1 = s.get(&format!("{PACK}/revisions/1")).await.json();
        assert_eq!(r1["definition"], definition(json!([thunderstore("Team-Old", "1.0.0")]), json!([])));
        assert_eq!(r1["owner"], "Team");
        let listed = s.get(&format!("{PACK}/revisions")).await.json();
        assert_eq!(
            listed["revisions"].as_array().unwrap().iter().map(|r| r["revision"].clone()).collect::<Vec<_>>(),
            [json!(2), json!(1)]
        );
        assert_eq!(s.get(&format!("{PACK}/revisions/9")).await.status, StatusCode::NOT_FOUND);
        assert_eq!(s.get(&format!("{PACK}/revisions/x")).await.status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn config_files_are_uploaded_before_the_push() {
        let s = server().await;
        let cfg = b"[General]\nEnabled = true\n".to_vec();
        let json_file = b"{}".to_vec();
        let d = definition(
            json!([]),
            json!([
                file("BepInEx/config/a.cfg", &cfg),
                file("BepInEx/config/sub/b.json", &json_file),
                file("BepInEx/config/c.cfg", &cfg)
            ]),
        );
        let first = push(&s, None, d.clone()).await;
        assert_eq!(first.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", first.text());
        let mut want = vec![sha256_hex(&cfg), sha256_hex(&json_file)];
        want.sort();
        assert_eq!(first.json()["missing"], json!(want), "each file once");

        let wrong = put_blob(&s, TOKEN, &sha256_hex(&cfg), json_file.clone()).await;
        assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
        assert_eq!(put_blob(&s, TOKEN, "ABC", cfg.clone()).await.status, StatusCode::BAD_REQUEST);
        assert_eq!(
            put_blob(&s, "wrong-token-000000", &sha256_hex(&cfg), cfg.clone()).await.status,
            StatusCode::UNAUTHORIZED
        );
        let big = vec![b'x'; MAX_FILE + 1];
        assert_eq!(put_blob(&s, TOKEN, &sha256_hex(&big), big).await.status, StatusCode::PAYLOAD_TOO_LARGE);

        assert_eq!(put_blob(&s, TOKEN, &sha256_hex(&cfg), cfg.clone()).await.status, StatusCode::CREATED);
        assert_eq!(put_blob(&s, TOKEN, &sha256_hex(&cfg), cfg.clone()).await.status, StatusCode::OK, "stored once");
        assert_eq!(push(&s, None, d.clone()).await.json()["missing"], json!([sha256_hex(&json_file)]));
        assert_eq!(put_blob(&s, TOKEN, &sha256_hex(&json_file), json_file.clone()).await.status, StatusCode::CREATED);
        assert_eq!(push(&s, None, d).await.status, StatusCode::CREATED);

        let got = s.get(&format!("/api/v2/blobs/{}", sha256_hex(&cfg))).await;
        assert_eq!((got.status, got.body.to_vec()), (StatusCode::OK, cfg));
        assert!(got.headers["cache-control"].to_str().unwrap().contains("immutable"));
        assert_eq!(s.get(&format!("/api/v2/blobs/{}", sha256_hex(b"nothing"))).await.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn only_the_owners_publishers_and_members_push() {
        let s = TestServer::new(
            |c| {
                accounts_on(c);
                c.publishers =
                    vec![Publisher { name: "team".into(), token: TOKEN.into(), owners: vec!["Team".into()] }];
            },
            &[("valheim/Team-Old-1.0.0.zip", package_zip("Old", "1.0.0", &[]))],
        )
        .await;
        let d = || json!({"base_revision": null, "definition": definition(json!([]), json!([]))});
        let other = push_as(&s, "/api/v2/communities/valheim/modpacks/Else/Pack", TOKEN, d()).await;
        assert_eq!(other.status, StatusCode::FORBIDDEN);

        let me = s.account("me", UserState::Active);
        s.state.db.create_team("Crew", me.user_id).unwrap();
        let mine = "mh_mine-0000000000000000";
        s.state.db.create_scoped_token(me.user_id, &hash_secret(mine), "Strata", TokenScope::Modpacks).unwrap();
        let crew = "/api/v2/communities/valheim/modpacks/Crew/Pack";
        assert_eq!(push_as(&s, crew, mine, d()).await.status, StatusCode::CREATED);
        assert_eq!(
            push_as(&s, "/api/v2/communities/valheim/modpacks/crew/Pack", mine, d()).await.status,
            StatusCode::FORBIDDEN,
            "team names are exact"
        );
        assert_eq!(push_as(&s, PACK, mine, d()).await.status, StatusCode::FORBIDDEN, "not a member of Team");

        let loner = s.account("loner", UserState::Active);
        let theirs = "mh_loner-000000000000000";
        s.state.db.create_token(loner.user_id, &hash_secret(theirs), "ci").unwrap();
        assert_eq!(put_blob(&s, theirs, &sha256_hex(b"x"), b"x".to_vec()).await.status, StatusCode::FORBIDDEN);

        let waiting = s.account("waiting", UserState::Pending);
        let pending = "mh_waiting-00000000000000";
        s.state.db.create_token(waiting.user_id, &hash_secret(pending), "ci").unwrap();
        assert_eq!(push_as(&s, crew, pending, d()).await.status, StatusCode::FORBIDDEN);

        let package = s.publish_with_token("valheim", mine, package_zip("New", "1.0.0", &[])).await;
        assert_eq!(package.status, StatusCode::FORBIDDEN, "{}", package.text());
        assert_eq!(package.json()["error"], "this token may only publish modpacks");
        assert!(s.leftovers("valheim").is_empty());
    }

    #[tokio::test]
    async fn definitions_are_checked() {
        let s = server().await;
        let own = json!({"id": "own", "name": "This server", "listing_url": "http://modhost.test/c/valheim/api/v1/package-listing-index/", "api_base": "http://modhost.test"});
        let cases = [
            (json!({"format": 2, "community": "valheim", "mods": []}), "format 2"),
            (json!({"format": 1, "community": "other", "mods": []}), "not \"valheim\""),
            (json!({"format": 1, "community": "valheim", "mods": [], "extra": 1}), "unknown field"),
            (
                definition(json!([{"source": "mine", "name": "A-B", "version": "1", "enabled": true}]), json!([])),
                "does not list",
            ),
            (definition(json!([thunderstore("NoOwner", "1.0.0")]), json!([])), "Owner-Name"),
            (
                definition(json!([thunderstore("A-B", "1.0.0"), thunderstore("a-b", "2.0.0")]), json!([])),
                "listed twice",
            ),
            (
                definition(json!([{"source": "nexus", "name": "Mod", "version": "1", "enabled": true}]), json!([])),
                "mod_id",
            ),
            (definition(json!([]), json!([file("BepInEx/config/../plugins/x.cfg", b"x")])), "not a config file path"),
            (definition(json!([]), json!([file("BepInEx\\config\\x.cfg", b"x")])), "not a config file path"),
            (definition(json!([]), json!([file("BepInEx/plugins/x.cfg", b"x")])), "not a config file path"),
            (definition(json!([]), json!([file("BepInEx/config/x.dll", b"x")])), "not a config file path"),
            (
                definition(json!([]), json!([file("BepInEx/config/x.cfg", b"x"), file("BepInEx/config/X.cfg", b"y")])),
                "listed twice",
            ),
            (definition(json!([]), json!([{"path": "BepInEx/config/x.cfg", "sha256": "ABC", "size": 1}])), "sha256"),
            (
                json!({"format": 1, "community": "valheim", "mods": [], "sources": [{"id": "x", "name": "X", "listing_url": "http://mods.example/c/valheim/api/v1/package/", "api_base": "http://mods.example"}]}),
                "not an https address",
            ),
            (
                json!({"format": 1, "community": "valheim", "mods": [], "sources": [{"id": "thunderstore", "name": "X", "listing_url": "https://a.example/", "api_base": "https://a.example"}]}),
                "cannot be a source id",
            ),
        ];
        for (d, error) in cases {
            let res = push(&s, None, d.clone()).await;
            assert_eq!(res.status, StatusCode::BAD_REQUEST, "{d}: {}", res.text());
            assert!(res.json()["error"].as_str().unwrap().contains(error), "{d}: {}", res.text());
        }
        let bad_name = push_as(
            &s,
            "/api/v2/communities/valheim/modpacks/Team/Bad-Name",
            TOKEN,
            json!({"base_revision": null, "definition": definition(json!([]), json!([]))}),
        )
        .await;
        assert_eq!(bad_name.status, StatusCode::BAD_REQUEST);

        let ok = json!({"format": 1, "community": "valheim", "sources": [own, {"id": "local-box", "name": "Box", "listing_url": "http://127.0.0.1:8791/c/valheim/api/v1/package/", "api_base": "http://127.0.0.1:8791"}],
            "mods": [{"source": "own", "name": "Team-Old", "version": "1.0.0", "enabled": false},
                     {"source": "local-box", "name": "A-B", "version": "1", "enabled": true},
                     {"source": "nexus", "name": "Better UI", "display_name": "Better UI", "version": "2.1", "mod_id": 189, "file_id": 4511, "enabled": true}],
            "config": []});
        let res = push(&s, None, ok.clone()).await;
        assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
        assert_eq!(s.get(&format!("{PACK}/revisions/1")).await.json()["definition"], ok, "stored as sent");
    }

    #[tokio::test]
    async fn lists_and_searches_a_communitys_modpacks() {
        let s = server().await;
        let empty = json!({"base_revision": null, "definition": definition(json!([]), json!([])), "description": "Cozy building"});
        for name in ["Alpha", "Beta", "Gamma"] {
            let uri = format!("/api/v2/communities/valheim/modpacks/Team/{name}");
            assert_eq!(push_as(&s, &uri, TOKEN, empty.clone()).await.status, StatusCode::CREATED);
        }
        let other = "/api/v2/communities/valheim/modpacks/Solo/Delta";
        let solo =
            json!({"base_revision": null, "definition": definition(json!([]), json!([])), "description": "Hard mode"});
        assert_eq!(push_as(&s, other, ANY, solo).await.status, StatusCode::CREATED);

        let all = s.get("/api/v2/communities/valheim/modpacks?sort=name&per_page=2").await.json();
        assert_eq!(all["total"], 4);
        let names: Vec<_> = all["modpacks"].as_array().unwrap().iter().map(|p| p["name"].clone()).collect();
        assert_eq!(names, [json!("Alpha"), json!("Beta")]);
        let page2 = s.get("/api/v2/communities/valheim/modpacks?sort=name&per_page=2&page=2").await.json();
        assert_eq!(page2["modpacks"][1]["name"], "Gamma");
        let found = s.get("/api/v2/communities/valheim/modpacks?q=hard").await.json();
        assert_eq!((found["total"].clone(), found["modpacks"][0]["owner"].clone()), (json!(1), json!("Solo")));
        assert_eq!(found["modpacks"][0]["description"], "Hard mode");
        assert_eq!(s.get("/api/v2/communities/valheim/modpacks?sort=stars").await.status, StatusCode::BAD_REQUEST);
        assert_eq!(s.get("/api/v2/communities/nowhere/modpacks").await.status, StatusCode::NOT_FOUND);
        assert_eq!(s.get("/api/v2/communities/valheim/modpacks/Team/Nope").await.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn unused_settings_files_are_removed() {
        let s = server().await;
        let (kept, dropped, young) = (b"kept".to_vec(), b"dropped".to_vec(), b"young".to_vec());
        for bytes in [&kept, &dropped, &young] {
            put_blob(&s, TOKEN, &sha256_hex(bytes), bytes.clone()).await;
        }
        push(&s, None, definition(json!([]), json!([file("BepInEx/config/a.cfg", &dropped)]))).await;
        push(&s, Some(1), definition(json!([]), json!([file("BepInEx/config/a.cfg", &kept)]))).await;
        assert_eq!(remove_unused_blobs(&s.state, Duration::from_secs(3600)).unwrap(), 0, "all are new");
        assert_eq!(remove_unused_blobs(&s.state, Duration::ZERO).unwrap(), 1, "only the unnamed one");
        assert!(!blob_path(&s.state.config, &sha256_hex(&young)).exists());
        assert!(blob_path(&s.state.config, &sha256_hex(&dropped)).exists(), "revision 1 still names it");
        let pack = s.state.db.modpack("valheim", "Team", "Pack").unwrap().unwrap();
        s.state.db.delete_modpack(pack.id).unwrap();
        assert_eq!(remove_unused_blobs(&s.state, Duration::ZERO).unwrap(), 2);
    }

    #[test]
    fn diffs_name_what_changed() {
        let def = |v: Value| serde_json::from_value::<Definition>(v).unwrap();
        let nexus = |file: u64| json!({"source": "nexus", "name": "Ui", "version": "1", "mod_id": 5, "file_id": file, "enabled": true});
        let off = json!({"source": "thunderstore", "name": "A-Off", "version": "1", "enabled": false});
        let old = def(definition(
            json!([
                thunderstore("A-Same", "1"),
                thunderstore("A-Gone", "1"),
                thunderstore("A-Up", "1"),
                thunderstore("A-Off", "1"),
                nexus(1)
            ]),
            json!([
                file("BepInEx/config/same.cfg", b"1"),
                file("BepInEx/config/gone.cfg", b"1"),
                file("BepInEx/config/edit.cfg", b"1")
            ]),
        ));
        let new = def(definition(
            json!([thunderstore("A-Same", "1"), thunderstore("A-Up", "2"), off, thunderstore("A-New", "1"), nexus(2)]),
            json!([
                file("BepInEx/config/same.cfg", b"1"),
                file("BepInEx/config/edit.cfg", b"2"),
                file("BepInEx/config/new.cfg", b"1")
            ]),
        ));
        let d = diff(&old, &new);
        let names = |v: &[&ModRef]| v.iter().map(|m| m.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&d.added), ["A-New"]);
        assert_eq!(names(&d.removed), ["A-Gone"]);
        assert_eq!(
            d.updated.iter().map(|(o, n)| (o.version.as_str(), n.name.as_str())).collect::<Vec<_>>(),
            [("1", "A-Up"), ("1", "Ui")]
        );
        assert_eq!(names(&d.switched_off), ["A-Off"]);
        assert!(d.switched_on.is_empty());
        assert_eq!(
            (d.files_added, d.files_removed, d.files_changed),
            (vec!["BepInEx/config/new.cfg"], vec!["BepInEx/config/gone.cfg"], vec!["BepInEx/config/edit.cfg"])
        );
        assert!(diff(&new, &new).is_empty());
    }

    #[test]
    fn urls_are_https_or_this_machine() {
        let own = "http://modhost.test";
        for ok in [
            "https://a.example/x",
            "http://localhost:8080/",
            "http://127.0.0.1/",
            "http://[::1]:5/",
            "http://modhost.test/c/",
        ] {
            assert!(url_allowed(ok, own), "{ok}");
        }
        for bad in [
            "http://a.example/",
            "ftp://x/",
            "https://user@a.example/",
            "http://modhost.test.evil.example/",
            "https:///x",
            "https://a b/",
        ] {
            assert!(!url_allowed(bad, own), "{bad}");
        }
    }
}
