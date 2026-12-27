//! `POST /api/v2/communities/{c}/packages`: publish one package zip, or a bundle zip holding package
//! zips and optional `packages.json` / `packages.yaml` metadata. All or nothing: either every package
//! and the metadata are written, or nothing is. Also `GET /api/v2/current-user`, which checks a token the same way.

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::multipart::Field;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use http_body_util::BodyExt;
use serde::{Deserialize, Serialize};
use tempfile::{NamedTempFile, TempPath};
use tokio::io::AsyncWriteExt;
use tracing::{error, info};
use zip::ZipArchive;

use crate::auth::{self, hash_secret};
use crate::config::Publisher;
use crate::db::{TokenScope, UserState};
use crate::metadata::{self, Metadata};
use crate::package::{Contents, has_root_manifest, read_contents, resolve_owner};
use crate::server::AppState;
use crate::v2::{ApiError, FileError, version_out};

const METADATA_CAP: u64 = 1 << 20;
/// User API tokens start with this, so they are told apart from the config's `publishers` tokens at a glance.
pub const TOKEN_PREFIX: &str = "mh_";

/// Who is publishing: a token from the config, or a signed-up user publishing for their teams.
#[derive(Debug, Clone)]
pub enum Uploader {
    Publisher(Publisher),
    User { id: i64, username: String, teams: Vec<String> },
}

impl Uploader {
    pub fn label(&self) -> String {
        match self {
            Uploader::Publisher(p) => format!("publisher {}", p.name),
            Uploader::User { username, .. } => username.clone(),
        }
    }

    fn user_id(&self) -> Option<i64> {
        match self {
            Uploader::Publisher(_) => None,
            Uploader::User { id, .. } => Some(*id),
        }
    }

    pub(crate) fn may_publish(&self, owner: &str) -> bool {
        match self {
            Uploader::Publisher(p) => p.may_publish(owner),
            Uploader::User { teams, .. } => teams.iter().any(|t| t == owner),
        }
    }

    fn sole_owner(&self) -> Option<&str> {
        match self {
            Uploader::Publisher(p) => p.sole_owner(),
            Uploader::User { teams, .. } => match teams.as_slice() {
                [only] => Some(only),
                _ => None,
            },
        }
    }

    pub(crate) fn refusal(&self, owner: &str) -> String {
        match self {
            Uploader::Publisher(_) => format!("this token may not publish for {owner}"),
            Uploader::User { .. } => format!("you are not a member of the team {owner}"),
        }
    }
}

#[derive(Deserialize)]
pub struct PublishQuery {
    pub owner: Option<String>,
}

pub async fn publish(
    State(state): State<Arc<AppState>>,
    UrlPath(c): UrlPath<String>,
    query: Result<Query<PublishQuery>, QueryRejection>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    let uploader = authenticate_publish(&state, &headers)?;
    let Query(query) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let dir = community_dir(&state, &c).await?;
    let upload = receive(body, &dir, state.config.max_upload_mb << 20).await?;
    let outcome = publish_upload(&state, &c, &uploader, query.owner, upload).await?;
    published_response(&state, &c, outcome)
}

/// `201` with the versions a publish listed and the packages whose metadata it changed.
pub fn published_response(state: &AppState, c: &str, outcome: Outcome) -> Result<Response, ApiError> {
    let index = state.index();
    let community = index.community(c).ok_or_else(|| ApiError::internal("community vanished after publishing"))?;
    let published: Vec<_> = outcome
        .published
        .iter()
        .filter_map(|(owner, name, version)| {
            let p = community.package(owner, name)?;
            Some(version_out(&state.urls, c, p, p.version(version)?))
        })
        .collect();

    #[derive(Serialize)]
    struct Out<'a> {
        published: Vec<crate::v2::VersionOut<'a>>,
        metadata_updated: Vec<String>,
    }
    Ok((StatusCode::CREATED, Json(Out { published, metadata_updated: outcome.metadata_updated })).into_response())
}

/// `GET /api/v2/current-user`: which teams the request's token may publish under, so a client can check a
/// token without publishing anything.
pub async fn current_user(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Result<Response, ApiError> {
    #[derive(Serialize)]
    struct Team<'a> {
        name: &'a str,
    }
    #[derive(Serialize)]
    struct Out<'a> {
        kind: &'static str,
        name: &'a str,
        teams: Vec<Team<'a>>,
        any_team: bool,
    }
    let uploader = authenticate(&state, &headers, false)?;
    let out = match &uploader {
        // Owners listed beside "*" change nothing a publish accepts, so they are not offered as the token's teams.
        Uploader::Publisher(p) if p.any_owner() => {
            Out { kind: "publisher", name: &p.name, teams: Vec::new(), any_team: true }
        }
        Uploader::Publisher(p) => Out {
            kind: "publisher",
            name: &p.name,
            teams: p.owners.iter().map(|name| Team { name }).collect(),
            any_team: false,
        },
        Uploader::User { username, teams, .. } => Out {
            kind: "user",
            name: username,
            teams: teams.iter().map(|name| Team { name }).collect(),
            any_team: false,
        },
    };
    Ok(Json(out).into_response())
}

/// Who the request's Bearer token publishes as. `current_user` shares this so the two cannot disagree about a
/// token; only requests that change something pass `record`, which stamps the token's last use and saves a config
/// admin's approval.
pub(crate) fn authenticate(state: &AppState, headers: &HeaderMap, record: bool) -> Result<Uploader, ApiError> {
    let unauthorized =
        || ApiError::new(StatusCode::UNAUTHORIZED, "a valid `Authorization: Bearer <token>` header is required");
    let token = bearer(headers).ok_or_else(unauthorized)?;
    if let Some(publisher) = state.config.publisher(token) {
        return Ok(Uploader::Publisher(publisher.clone()));
    }
    if !state.config.sign_in_enabled() || !token.starts_with(TOKEN_PREFIX) {
        return Err(unauthorized());
    }
    let hash = hash_secret(token);
    let found = if record { state.db.token_user(&hash) } else { state.db.find_token_user(&hash) };
    let user = found.map_err(ApiError::internal)?.ok_or_else(unauthorized)?;
    let user_state = if record { auth::effective_state(state, &user) } else { auth::approved_state(state, &user) };
    match user_state {
        UserState::Active => {}
        UserState::Pending => {
            return Err(ApiError::new(StatusCode::FORBIDDEN, "this account is waiting for an admin's approval"));
        }
        UserState::Disabled => return Err(ApiError::new(StatusCode::FORBIDDEN, "this account is disabled")),
    }
    let teams = state.db.teams_of(user.id).map_err(ApiError::internal)?;
    Ok(Uploader::User { id: user.id, username: user.username, teams: teams.into_iter().map(|(t, _)| t.name).collect() })
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ").map(str::trim)
}

/// Who is publishing mod files, for the requests that do.
pub fn authenticate_publish(state: &AppState, headers: &HeaderMap) -> Result<Uploader, ApiError> {
    let uploader = authenticate(state, headers, true)?;
    refuse_modpack_tokens(state, headers)?;
    Ok(uploader)
}

/// Refuses a token made for Strata (scope `modpacks`) on anything that writes mod files.
fn refuse_modpack_tokens(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    let Some(token) = bearer(headers).filter(|t| t.starts_with(TOKEN_PREFIX)) else { return Ok(()) };
    match state.db.token_scope(&hash_secret(token)).map_err(ApiError::internal)? {
        Some(TokenScope::Modpacks) => Err(ApiError::new(StatusCode::FORBIDDEN, "this token may only publish modpacks")),
        _ => Ok(()),
    }
}

/// The community's folder, created when the community is configured to serve packages but has no folder yet.
pub async fn community_dir(state: &AppState, c: &str) -> Result<PathBuf, ApiError> {
    match state.index().community(c).map(|c| c.serves_packages) {
        None => return Err(ApiError::not_found(format!("there is no community {c:?}"))),
        Some(false) => return Err(ApiError::not_found(format!("the community {c:?} holds only modpacks"))),
        Some(true) => {}
    }
    let dir = state.config.packages_dir.join(c);
    tokio::fs::create_dir_all(&dir).await.map_err(ApiError::internal)?;
    Ok(dir)
}

pub struct Outcome {
    /// (owner, name, version) of each published version.
    pub published: Vec<(String, String, String)>,
    pub metadata_updated: Vec<String>,
}

/// Validates and publishes a received upload, then lists it. Used by the API and the upload page. Without an
/// `owner`, a package that names none belongs to the uploader's only team.
pub async fn publish_upload(
    state: &Arc<AppState>,
    c: &str,
    uploader: &Uploader,
    owner: Option<String>,
    upload: NamedTempFile,
) -> Result<Outcome, ApiError> {
    let fallback_owner = owner.or_else(|| uploader.sole_owner().map(str::to_string));
    let dir = state.config.packages_dir.join(c);
    let limit = state.config.max_upload_mb << 20;
    // One at a time, so two uploads of one version cannot both pass the exists check.
    let _one_at_a_time = state.publish_lock.lock().await;
    let existing: HashSet<String> = state
        .index()
        .community(c)
        .map(|community| {
            community.packages.iter().flat_map(|p| p.versions.iter().map(|v| v.full_name.clone())).collect()
        })
        .unwrap_or_default();
    let job = Job { dir, limit, fallback_owner, uploader: uploader.clone(), existing };
    let outcome = tokio::task::spawn_blocking(move || job.run(upload)).await.map_err(ApiError::internal)??;
    state.rescan().await;

    let names: Vec<String> = outcome.published.iter().map(|(o, n, v)| format!("{o}-{n}-{v}")).collect();
    for name in &names {
        if let Err(e) = state.db.log_upload(&uploader.label(), uploader.user_id(), c, name) {
            error!("recording the upload of {name} failed: {e}");
        }
    }
    info!(uploader = %uploader.label(), community = %c, "published {names:?}, metadata for {:?}", outcome.metadata_updated);
    Ok(outcome)
}

/// Where an upload's bytes come from: a raw request body, or the file field of a form.
pub trait Chunks {
    async fn next_chunk(&mut self) -> Result<Option<Bytes>, String>;
}

impl Chunks for Body {
    async fn next_chunk(&mut self) -> Result<Option<Bytes>, String> {
        while let Some(frame) = self.frame().await {
            if let Ok(data) = frame.map_err(|e| e.to_string())?.into_data() {
                return Ok(Some(data));
            }
        }
        Ok(None)
    }
}

impl Chunks for Field<'_> {
    async fn next_chunk(&mut self) -> Result<Option<Bytes>, String> {
        self.chunk().await.map_err(|e| e.to_string())
    }
}

/// Streams the upload into a temporary file next to its destination, so publishing ends with a rename.
pub async fn receive(mut source: impl Chunks, dir: &Path, limit: u64) -> Result<NamedTempFile, ApiError> {
    let temp = temp_in(dir).map_err(ApiError::internal)?;
    let mut file = tokio::fs::File::from_std(temp.as_file().try_clone().map_err(ApiError::internal)?);
    let mut total = 0u64;
    while let Some(data) =
        source.next_chunk().await.map_err(|e| ApiError::bad_request(format!("reading the upload failed: {e}")))?
    {
        total += data.len() as u64;
        if total > limit {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("uploads are limited to {} MiB", limit >> 20),
            ));
        }
        file.write_all(&data).await.map_err(ApiError::internal)?;
    }
    file.flush().await.map_err(ApiError::internal)?;
    if total == 0 {
        return Err(ApiError::bad_request("the upload is empty; send the zip as the body"));
    }
    Ok(temp)
}

pub fn temp_in(dir: &Path) -> std::io::Result<NamedTempFile> {
    // A leading dot and no .zip extension keep the scanner away from half-written files.
    tempfile::Builder::new().prefix(".strata-mod-host-").suffix(".tmp").tempfile_in(dir)
}

struct Staged {
    temp: TempPath,
    /// Where it came from: "upload", or its name inside a bundle.
    label: String,
    file_name: Option<String>,
    contents: Contents,
}

struct Job {
    dir: PathBuf,
    limit: u64,
    fallback_owner: Option<String>,
    uploader: Uploader,
    existing: HashSet<String>,
}

impl Job {
    fn run(self, upload: NamedTempFile) -> Result<Outcome, ApiError> {
        let (staged, update) = self.stage(upload)?;

        let mut invalid = Vec::new();
        let mut forbidden = Vec::new();
        let mut conflicts = Vec::new();
        let mut batch = HashSet::new();
        let mut plan = Vec::new();
        for s in staged {
            let manifest = &s.contents.manifest;
            let owner = match resolve_owner(s.file_name.as_deref(), manifest, self.fallback_owner.as_deref())
                .and_then(|owner| manifest.check_owner(&owner).map(|()| owner))
            {
                Ok(owner) => owner,
                Err(error) => {
                    invalid.push(FileError { file: s.label, error });
                    continue;
                }
            };
            let full_name = manifest.full_name(&owner);
            let dest = self.dir.join(format!("{full_name}.zip"));
            if !self.uploader.may_publish(&owner) {
                forbidden.push(FileError { file: s.label, error: self.uploader.refusal(&owner) });
            } else if !batch.insert(full_name.clone()) {
                invalid.push(FileError { file: s.label, error: format!("{full_name} is in the upload twice") });
            } else if self.existing.contains(&full_name) || dest.exists() {
                conflicts.push(FileError { file: s.label, error: format!("{full_name} already exists") });
            } else {
                plan.push((s, owner, dest));
            }
        }
        for key in update.iter().flat_map(|m| m.keys()) {
            let owner = key.split('-').next().unwrap_or_default();
            if !self.uploader.may_publish(owner) {
                forbidden.push(FileError {
                    file: "packages metadata".into(),
                    error: format!("{}, so {key} cannot be changed", self.uploader.refusal(owner)),
                });
            }
        }
        if !invalid.is_empty() {
            return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "the upload is not valid").with_files(invalid));
        }
        if !forbidden.is_empty() {
            return Err(
                ApiError::new(StatusCode::FORBIDDEN, "not allowed to publish all of this").with_files(forbidden)
            );
        }
        if !conflicts.is_empty() {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "published versions cannot be replaced; bump the version number",
            )
            .with_files(conflicts));
        }

        let metadata_path = self.dir.join(metadata::FILE_NAME);
        let merged = match update {
            Some(update) => {
                let mut stored = metadata::load(&metadata_path).map_err(|e| {
                    ApiError::new(
                        StatusCode::CONFLICT,
                        format!("the server's {} is invalid, so it was not changed: {e}", metadata::FILE_NAME),
                    )
                })?;
                let keys: Vec<String> = update.keys().cloned().collect();
                metadata::merge(&mut stored, update);
                Some((stored, keys))
            }
            None => None,
        };

        let mut published = Vec::new();
        for (s, owner, dest) in plan {
            s.temp
                .persist_noclobber(&dest)
                .map_err(|e| ApiError::internal(format!("{}: {}", dest.display(), e.error)))?;
            let m = s.contents.manifest;
            published.push((owner, m.name, m.version_number));
        }
        let mut metadata_updated = Vec::new();
        if let Some((stored, keys)) = merged {
            metadata::save(&metadata_path, &stored).map_err(ApiError::internal)?;
            metadata_updated = keys;
        }
        Ok(Outcome { published, metadata_updated })
    }

    fn stage(&self, upload: NamedTempFile) -> Result<(Vec<Staged>, Option<Metadata>), ApiError> {
        let invalid = |file: &str, error: String| {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "the upload is not valid")
                .with_files(vec![FileError { file: file.into(), error }])
        };
        let open = |path: &Path| File::open(path).map(BufReader::new).map_err(ApiError::internal);
        let mut zip =
            ZipArchive::new(open(upload.path())?).map_err(|e| invalid("upload", format!("not a readable zip: {e}")))?;

        if has_root_manifest(&zip) {
            drop(zip);
            let contents = read_contents(open(upload.path())?).map_err(|e| invalid("upload", e))?;
            let staged = Staged { temp: upload.into_temp_path(), label: "upload".into(), file_name: None, contents };
            return Ok((vec![staged], None));
        }

        let mut staged = Vec::new();
        let mut errors = Vec::new();
        let mut metadata: Option<Metadata> = None;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(|e| invalid("upload", e.to_string()))?;
            let name = entry.name().map_err(|e| invalid("upload", e.to_string()))?.into_owned();
            if entry.is_dir() || name.contains(['/', '\\']) {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".zip") {
                let temp = temp_in(&self.dir).map_err(ApiError::internal)?;
                let copied = std::io::copy(&mut (&mut entry).take(self.limit + 1), &mut temp.as_file())
                    .map_err(|e| invalid(&name, e.to_string()))?;
                if copied > self.limit {
                    errors.push(FileError { file: name, error: format!("larger than {} MiB", self.limit >> 20) });
                    continue;
                }
                match read_contents(open(temp.path())?) {
                    Ok(contents) => staged.push(Staged {
                        temp: temp.into_temp_path(),
                        label: name.clone(),
                        file_name: Some(name),
                        contents,
                    }),
                    Err(error) => errors.push(FileError { file: name, error }),
                }
            } else if lower == "packages.json" || lower == "packages.yaml" {
                let mut buf = Vec::new();
                (&mut entry).take(METADATA_CAP + 1).read_to_end(&mut buf).map_err(|e| invalid(&name, e.to_string()))?;
                let parsed = if buf.len() as u64 > METADATA_CAP {
                    Err("larger than 1 MiB".to_string())
                } else if lower.ends_with(".json") {
                    metadata::parse_json(&buf)
                } else {
                    std::str::from_utf8(&buf).map_err(|e| e.to_string()).and_then(metadata::parse_yaml)
                };
                match parsed {
                    Ok(m) => metadata::merge(metadata.get_or_insert_default(), m),
                    Err(error) => errors.push(FileError { file: name, error }),
                }
            }
        }
        if !errors.is_empty() {
            return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "the upload is not valid").with_files(errors));
        }
        if staged.is_empty() && metadata.is_none() {
            return Err(invalid(
                "upload",
                "neither a package (manifest.json at its root) nor a bundle of package zips and packages.json".into(),
            ));
        }
        Ok((staged, metadata))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Publisher;
    use crate::testutil::*;
    use axum::extract::Request;
    use serde_json::{Value, json};

    const TOKEN: &str = "token-for-team-0001";
    const ANY: &str = "token-for-anyone-01";

    async fn server() -> TestServer {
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

    async fn post(s: &TestServer, query: &str, token: Option<&str>, body: Vec<u8>) -> TestResponse {
        let mut req = Request::post(format!("/api/v2/communities/valheim/packages{query}"));
        if let Some(token) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        s.send(req.body(Body::from(body)).unwrap()).await
    }

    #[tokio::test]
    async fn needs_a_known_token() {
        let s = server().await;
        let zip = package_zip("New", "1.0.0", &[]);
        assert_eq!(post(&s, "", None, zip.clone()).await.status, StatusCode::UNAUTHORIZED);
        let bad = post(&s, "", Some("wrong-token-000000"), zip.clone()).await;
        assert_eq!(bad.status, StatusCode::UNAUTHORIZED);
        assert!(bad.json()["error"].as_str().unwrap().contains("Bearer"));
        let other_owner = post(&s, "?owner=Someone", Some(TOKEN), zip).await;
        assert_eq!(other_owner.status, StatusCode::FORBIDDEN);
        let none = TestServer::new(|_| {}, &[("valheim/Team-Old-1.0.0.zip", package_zip("Old", "1.0.0", &[]))]).await;
        assert_eq!(post(&none, "", Some(TOKEN), package_zip("X", "1.0.0", &[])).await.status, StatusCode::UNAUTHORIZED);
        assert!(s.leftovers("valheim").is_empty());
    }

    #[tokio::test]
    async fn single_package_is_listed_at_once() {
        let s = server().await;
        let m = manifest_with("New", "1.0.0", json!({"load_priority": 3, "incompatibilities": ["Team-Old"]}));
        let res = post(&s, "", Some(TOKEN), package_zip_with(&m, &[])).await;
        assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
        let body = res.json();
        assert_eq!(body["published"][0]["full_name"], "Team-New-1.0.0");
        assert_eq!(body["published"][0]["load_priority"], 3);
        assert_eq!(body["metadata_updated"], json!([]));
        assert!(s.packages().join("valheim/Team-New-1.0.0.zip").exists());
        assert!(s.leftovers("valheim").is_empty());

        let listing: Vec<Value> = s.get("/c/valheim/api/v1/package/").await.json_as();
        assert!(listing.iter().any(|p| p["full_name"] == "Team-New"));

        let again = post(&s, "", Some(TOKEN), package_zip_with(&m, &[])).await;
        assert_eq!(again.status, StatusCode::CONFLICT);
        assert_eq!(again.json()["files"][0]["error"], "Team-New-1.0.0 already exists");
        let existing = post(&s, "", Some(TOKEN), package_zip("Old", "1.0.0", &[])).await;
        assert_eq!(existing.status, StatusCode::CONFLICT);

        let admin_needs_owner = post(&s, "", Some(ANY), package_zip("Other", "1.0.0", &[])).await;
        assert_eq!(admin_needs_owner.status, StatusCode::UNPROCESSABLE_ENTITY);
        let admin = post(&s, "?owner=Guest", Some(ANY), package_zip("Other", "1.0.0", &[])).await;
        assert_eq!(admin.status, StatusCode::CREATED, "{}", admin.text());
        assert!(s.packages().join("valheim/Guest-Other-1.0.0.zip").exists());
    }

    #[tokio::test]
    async fn packages_for_each_loader_publish_and_list() {
        let s = TestServer::new(
            |c| {
                c.publishers =
                    vec![Publisher { name: "team".into(), token: TOKEN.into(), owners: vec!["Team".into()] }];
                for id in ["v-rising", "hades-ii"] {
                    c.communities.push(crate::config::CommunityConfig {
                        identifier: id.into(),
                        packages: Some(true),
                        ..Default::default()
                    });
                }
            },
            &[],
        )
        .await;
        let vrising = package_zip_with(
            &manifest("Bloodline", "1.0.0", &["BepInEx-BepInExPack_V_Rising-1.733.2"]),
            &[("plugins/Bloodline.dll", b"MZ")],
        );
        let lua = manifest("Boons", "1.0.0", &["Hell2Modding-Hell2Modding-1.0.78", "SGG_Modding-ModUtil-4.0.0"]);
        let hades = package_zip_with(
            &lua,
            &[
                ("plugins/main.lua", b"print('hi')"),
                ("plugins_data/boons.sjson", b"{}"),
                ("config/Team-Boons.cfg", b"x = 1"),
            ],
        );
        for (c, zip, name) in [("v-rising", vrising, "Bloodline"), ("hades-ii", hades, "Boons")] {
            let req = Request::post(format!("/api/v2/communities/{c}/packages"))
                .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
            let res = s.send(req.body(Body::from(zip.clone())).unwrap()).await;
            assert_eq!(res.status, StatusCode::CREATED, "{c}: {}", res.text());
            let listing: Vec<Value> = s.get(&format!("/c/{c}/api/v1/package/")).await.json_as();
            assert_eq!(listing[0]["full_name"], format!("Team-{name}"), "{c}");
            let download = listing[0]["versions"][0]["download_url"].as_str().unwrap().to_string();
            let file = s.get(download.trim_start_matches("http://modhost.test")).await;
            assert_eq!((file.status, file.body.as_ref()), (StatusCode::OK, zip.as_slice()), "{c}");
        }
    }

    #[tokio::test]
    async fn bundle_with_metadata() {
        let s = server().await;
        let bundle = zip_bytes(&[
            ("Team-One-1.0.0.zip", &package_zip("One", "1.0.0", &[])),
            ("two.zip", &package_zip("Two", "2.0.0", &["Team-One-1.0.0"])),
            (
                "packages.json",
                br#"{"Team-One": {"categories": ["Tools"], "pinned": true}, "Team-Old": {"deprecated": true}}"#,
            ),
            ("notes/readme.txt", b"ignored"),
        ]);
        let res = post(&s, "", Some(TOKEN), bundle).await;
        assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
        let body = res.json();
        let published: Vec<&str> =
            body["published"].as_array().unwrap().iter().map(|v| v["full_name"].as_str().unwrap()).collect();
        assert_eq!(published, ["Team-One-1.0.0", "Team-Two-2.0.0"]);
        assert_eq!(body["metadata_updated"], json!(["Team-Old", "Team-One"]));

        let yaml = std::fs::read_to_string(s.packages().join("valheim/packages.yaml")).unwrap();
        let stored = metadata::parse_yaml(&yaml).unwrap();
        assert_eq!(stored["Team-One"].categories.as_deref(), Some(&["Tools".to_string()][..]));
        assert_eq!(stored["Team-Old"].deprecated, Some(true));

        let one = s.get("/api/v2/communities/valheim/packages/Team/One").await.json();
        assert_eq!((one["is_pinned"].as_bool(), one["categories"][0]["slug"].as_str()), (Some(true), Some("tools")));
        assert_eq!(s.get("/api/v2/communities/valheim/packages/Team/Old").await.json()["is_deprecated"], true);

        let metadata_only = zip_bytes(&[("packages.yaml", b"Team-One:\n  pinned: false\n")]);
        let res = post(&s, "", Some(TOKEN), metadata_only).await;
        assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
        let one = s.get("/api/v2/communities/valheim/packages/Team/One").await.json();
        assert_eq!((one["is_pinned"].as_bool(), one["categories"][0]["name"].as_str()), (Some(false), Some("Tools")));
        assert!(s.leftovers("valheim").is_empty());
    }

    #[tokio::test]
    async fn invalid_uploads_write_nothing() {
        let s = server().await;
        let before = std::fs::read_dir(s.packages().join("valheim")).unwrap().count();
        let bundle = zip_bytes(&[
            ("Team-Good-1.0.0.zip", &package_zip("Good", "1.0.0", &[])),
            ("Team-Bad-1.0.0.zip", &zip_bytes(&[("manifest.json", b"{}")])),
            ("packages.json", br#"{"not an id": {}}"#),
        ]);
        let res = post(&s, "", Some(TOKEN), bundle).await;
        assert_eq!(res.status, StatusCode::UNPROCESSABLE_ENTITY);
        let body = res.json();
        let files: Vec<&str> = body["files"].as_array().unwrap().iter().map(|f| f["file"].as_str().unwrap()).collect();
        assert_eq!(files, ["Team-Bad-1.0.0.zip", "packages.json"]);

        let forbidden_meta = zip_bytes(&[
            ("Team-Good-1.0.0.zip", &package_zip("Good", "1.0.0", &[])),
            ("packages.json", br#"{"Other-Mod": {"pinned": true}}"#),
        ]);
        assert_eq!(post(&s, "", Some(TOKEN), forbidden_meta).await.status, StatusCode::FORBIDDEN);
        assert_eq!(post(&s, "", Some(TOKEN), b"not a zip".to_vec()).await.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(post(&s, "", Some(TOKEN), Vec::new()).await.status, StatusCode::BAD_REQUEST);
        let empty_bundle = zip_bytes(&[("readme.txt", b"hi")]);
        assert_eq!(post(&s, "", Some(TOKEN), empty_bundle).await.status, StatusCode::UNPROCESSABLE_ENTITY);
        let twice = zip_bytes(&[
            ("Team-Dup-1.0.0.zip", &package_zip("Dup", "1.0.0", &[])),
            ("dup.zip", &package_zip("Dup", "1.0.0", &[])),
        ]);
        assert_eq!(post(&s, "", Some(TOKEN), twice).await.status, StatusCode::UNPROCESSABLE_ENTITY);
        let unknown = Request::post("/api/v2/communities/nope/packages")
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .body(Body::from(package_zip("X", "1.0.0", &[])))
            .unwrap();
        assert_eq!(s.send(unknown).await.status, StatusCode::NOT_FOUND);

        assert_eq!(std::fs::read_dir(s.packages().join("valheim")).unwrap().count(), before);
    }

    #[tokio::test]
    async fn upload_size_is_limited() {
        let s = TestServer::new(
            |c| {
                c.max_upload_mb = 1;
                c.publishers = vec![Publisher { name: "t".into(), token: TOKEN.into(), owners: vec!["Team".into()] }];
            },
            &[("valheim/Team-Old-1.0.0.zip", package_zip("Old", "1.0.0", &[]))],
        )
        .await;
        let res = post(&s, "", Some(TOKEN), vec![0u8; (1 << 20) + 1]).await;
        assert_eq!(res.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(s.leftovers("valheim").is_empty());
    }

    async fn current_user(s: &TestServer, token: &str) -> TestResponse {
        s.get_with("/api/v2/current-user", &[("authorization", &format!("Bearer {token}"))]).await
    }

    async fn accounts_server(admins: &[&str]) -> TestServer {
        TestServer::new(
            |c| {
                accounts_on(c);
                c.admins = admins.iter().map(|a| a.to_string()).collect();
            },
            &[("valheim/Team-Old-1.0.0.zip", package_zip("Old", "1.0.0", &[]))],
        )
        .await
    }

    fn give_token(s: &TestServer, user_id: i64, token: &str) {
        s.state.db.create_token(user_id, &hash_secret(token), "ci").unwrap();
    }

    #[tokio::test]
    async fn current_user_lists_a_publishers_owners() {
        let s = server().await;
        let team = current_user(&s, TOKEN).await;
        assert_eq!(team.status, StatusCode::OK, "{}", team.text());
        assert_eq!(
            team.json(),
            json!({"kind": "publisher", "name": "team", "teams": [{"name": "Team"}], "any_team": false})
        );
        assert!(!team.text().contains(TOKEN));
        assert_eq!(
            current_user(&s, ANY).await.json(),
            json!({"kind": "publisher", "name": "admin", "teams": [], "any_team": true})
        );

        assert_eq!(s.get("/api/v2/current-user").await.status, StatusCode::UNAUTHORIZED);
        let wrong = current_user(&s, "wrong-token-000000").await;
        assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
        assert!(wrong.json()["error"].as_str().unwrap().contains("Bearer"));
        let basic = s.get_with("/api/v2/current-user", &[("authorization", &format!("Basic {TOKEN}"))]).await;
        assert_eq!(basic.status, StatusCode::UNAUTHORIZED);
        let account_token = current_user(&s, "mh_0123456789abcdef").await;
        assert_eq!(account_token.status, StatusCode::UNAUTHORIZED, "this server has no accounts");
    }

    #[tokio::test]
    async fn current_user_lists_an_accounts_teams_and_writes_nothing() {
        let s = accounts_server(&[FIRST_ACCOUNT_KEY]).await;
        let boss = s.account("boss", UserState::Pending);
        let me = s.account("me", UserState::Active);
        s.state.db.create_team("Beta", me.user_id).unwrap();
        s.state.db.create_team("Alpha", me.user_id).unwrap();
        let mine = "mh_mine-0000000000000000";
        give_token(&s, me.user_id, mine);

        let res = current_user(&s, mine).await;
        assert_eq!(res.status, StatusCode::OK, "{}", res.text());
        assert_eq!(
            res.json(),
            json!({"kind": "user", "name": "me", "teams": [{"name": "Alpha"}, {"name": "Beta"}], "any_team": false})
        );
        assert!(!res.text().contains(mine));
        assert!(s.state.db.tokens(me.user_id).unwrap()[0].last_used.is_none(), "asking is not a use");

        let listed = post(&s, "?owner=Alpha", Some(mine), package_zip("New", "1.0.0", &[])).await;
        assert_eq!(listed.status, StatusCode::CREATED, "{}", listed.text());
        let unlisted = post(&s, "?owner=Team", Some(mine), package_zip("New", "1.0.0", &[])).await;
        assert_eq!(unlisted.status, StatusCode::FORBIDDEN);
        assert!(s.state.db.tokens(me.user_id).unwrap()[0].last_used.is_some(), "publishing is");

        // A pending config admin publishes, and publishing saves the approval; asking answers alike and saves nothing.
        let boss_token = "mh_boss-0000000000000000";
        give_token(&s, boss.user_id, boss_token);
        let res = current_user(&s, boss_token).await;
        assert_eq!(res.json(), json!({"kind": "user", "name": "boss", "teams": [], "any_team": false}));
        assert_eq!(s.state.db.user(boss.user_id).unwrap().unwrap().state, UserState::Pending);

        assert_eq!(current_user(&s, "mh_unknown-0000000000000").await.status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn current_user_refuses_an_account_publishing_would_refuse() {
        let s = accounts_server(&[]).await;
        let waiting = s.account("waiting", UserState::Pending);
        let token = "mh_waiting-00000000000000";
        give_token(&s, waiting.user_id, token);

        let res = current_user(&s, token).await;
        assert_eq!(res.status, StatusCode::FORBIDDEN);
        assert_eq!(res.json(), json!({"error": "this account is waiting for an admin's approval"}));
        let publish = post(&s, "?owner=Team", Some(token), package_zip("New", "1.0.0", &[])).await;
        assert_eq!((publish.status, publish.json()), (res.status, res.json()));

        s.state.db.set_state(waiting.user_id, UserState::Disabled).unwrap();
        let res = current_user(&s, token).await;
        assert_eq!((res.status, res.json()), (StatusCode::FORBIDDEN, json!({"error": "this account is disabled"})));
    }
}
