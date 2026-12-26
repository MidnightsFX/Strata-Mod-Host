//! Publishing in parts, for a zip larger than a proxy in front of the server lets through in one request
//! (Cloudflare's takes 100 MB on its smaller plans). `POST .../uploads` starts one, each part is a `PUT`, and
//! `POST .../uploads/{id}/finish` joins them and publishes exactly like a single request.

use std::collections::HashMap;
use std::io::{Seek, copy};
use std::path::{Path as FilePath, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::auth::random_secret;
use crate::publish::{
    PublishQuery, Uploader, authenticate_publish, community_dir, publish_upload, published_response, receive, temp_in,
};
use crate::server::{AppState, lock};
use crate::v2::ApiError;

/// An upload nothing was sent to for this long was abandoned.
const IDLE: Duration = Duration::from_secs(60 * 60);
/// Unfinished uploads take disk space, so starting one more drops the uploader's least recently used.
const MAX_OPEN: usize = 4;

pub type PartUploads = HashMap<String, PartUpload>;

pub struct PartUpload {
    community: String,
    /// `Uploader::label` of whoever started it; nobody else can touch it.
    uploader: String,
    owner: Option<String>,
    size: u64,
    part_size: u64,
    /// Each part is its own file, so a part sent again never changes one that is already being joined.
    parts: Vec<Option<NamedTempFile>>,
    last_used: Instant,
}

impl PartUpload {
    /// The exact length of part `number`, counted from 1, or `None` when the upload has no such part.
    fn part_len(&self, number: usize) -> Option<u64> {
        let before = (number.checked_sub(1)? as u64).checked_mul(self.part_size)?;
        (before < self.size).then(|| (self.size - before).min(self.part_size))
    }
}

pub fn routes() -> Router<Arc<AppState>> {
    let upload = "/api/v2/communities/{c}/uploads/{id}";
    Router::new()
        .route("/api/v2/communities/{c}/uploads", post(start))
        .route(upload, delete(abandon))
        .route(&format!("{upload}/parts/{{number}}"), put(part).layer(DefaultBodyLimit::disable()))
        .route(&format!("{upload}/finish"), post(finish))
}

pub fn dir(data_dir: &FilePath) -> PathBuf {
    data_dir.join("uploads")
}

/// Empties the parts folder: uploads do not outlive the server, and one that was killed left its files behind.
pub fn reset_dir(data_dir: &FilePath) -> std::io::Result<()> {
    let dir = dir(data_dir);
    match std::fs::remove_dir_all(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    std::fs::create_dir_all(dir)
}

pub fn drop_idle(state: &AppState) {
    lock(&state.part_uploads).retain(|_, u| u.last_used.elapsed() < IDLE);
}

fn no_such_upload() -> ApiError {
    ApiError::not_found("there is no such upload; it was finished, abandoned or left idle too long")
}

/// The upload `id`, when `uploader` started it in community `c`.
fn find<'a>(
    uploads: &'a mut PartUploads,
    c: &str,
    id: &str,
    uploader: &Uploader,
) -> Result<&'a mut PartUpload, ApiError> {
    uploads.get_mut(id).filter(|u| u.community == c && u.uploader == uploader.label()).ok_or_else(no_such_upload)
}

#[derive(Deserialize)]
struct Start {
    size: u64,
}

/// Everything that can be refused without the zip is refused here, before the client sends any of it.
async fn start(
    State(state): State<Arc<AppState>>,
    Path(c): Path<String>,
    query: Result<Query<PublishQuery>, QueryRejection>,
    headers: HeaderMap,
    body: Result<Json<Start>, JsonRejection>,
) -> Result<Response, ApiError> {
    let uploader = authenticate_publish(&state, &headers)?;
    let Query(query) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    community_dir(&state, &c).await?;
    if let Some(owner) = query.owner.as_deref().filter(|owner| !uploader.may_publish(owner)) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, uploader.refusal(owner)));
    }
    let Json(Start { size }) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
    if size == 0 {
        return Err(ApiError::bad_request("the upload is empty"));
    }
    let limit = state.config.max_upload_mb;
    if size > limit << 20 {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, format!("uploads are limited to {limit} MiB")));
    }

    let part_size = state.config.upload_part_mb << 20;
    let part_count = size.div_ceil(part_size) as usize;
    let upload = PartUpload {
        community: c,
        uploader: uploader.label(),
        owner: query.owner,
        size,
        part_size,
        parts: (0..part_count).map(|_| None).collect(),
        last_used: Instant::now(),
    };
    let id = random_secret();
    let mut uploads = lock(&state.part_uploads);
    let mut open: Vec<(Instant, String)> = uploads
        .iter()
        .filter(|(_, u)| u.uploader == upload.uploader)
        .map(|(id, u)| (u.last_used, id.clone()))
        .collect();
    open.sort();
    for (_, oldest) in open.iter().rev().skip(MAX_OPEN - 1) {
        uploads.remove(oldest);
    }
    uploads.insert(id.clone(), upload);

    #[derive(Serialize)]
    struct Out {
        id: String,
        part_size: u64,
        part_count: usize,
    }
    Ok((StatusCode::CREATED, Json(Out { id, part_size, part_count })).into_response())
}

async fn part(
    State(state): State<Arc<AppState>>,
    Path((c, id, number)): Path<(String, String, usize)>,
    headers: HeaderMap,
    body: Body,
) -> Result<StatusCode, ApiError> {
    let uploader = authenticate_publish(&state, &headers)?;
    let expected = {
        let mut uploads = lock(&state.part_uploads);
        let upload = find(&mut uploads, &c, &id, &uploader)?;
        upload.last_used = Instant::now();
        upload.part_len(number).ok_or_else(|| {
            ApiError::not_found(format!("the upload has parts 1 to {}, not {number}", upload.parts.len()))
        })?
    };
    let wrong_size = || ApiError::bad_request(format!("part {number} must be exactly {expected} bytes"));
    let file = receive(body, &dir(&state.config.data_dir), expected)
        .await
        .map_err(|e| if e.status() == StatusCode::PAYLOAD_TOO_LARGE { wrong_size() } else { e })?;
    if file.as_file().metadata().map_err(ApiError::internal)?.len() != expected {
        return Err(wrong_size());
    }

    // Looked up again, because the upload may have been finished or abandoned while the part arrived.
    let mut uploads = lock(&state.part_uploads);
    let upload = find(&mut uploads, &c, &id, &uploader)?;
    upload.last_used = Instant::now();
    upload.parts[number - 1] = Some(file);
    Ok(StatusCode::NO_CONTENT)
}

/// Publishes the joined parts. The upload is gone afterwards even when it is refused, since a refused zip has to
/// change before it can be published; only missing parts leave it open.
async fn finish(
    State(state): State<Arc<AppState>>,
    Path((c, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let uploader = authenticate_publish(&state, &headers)?;
    let dir = community_dir(&state, &c).await?;
    let upload = {
        let mut uploads = lock(&state.part_uploads);
        let upload = find(&mut uploads, &c, &id, &uploader)?;
        let missing: Vec<String> =
            (1..).zip(&upload.parts).filter(|(_, p)| p.is_none()).map(|(n, _): (usize, _)| n.to_string()).collect();
        if !missing.is_empty() {
            return Err(ApiError::new(StatusCode::CONFLICT, format!("parts not sent yet: {}", missing.join(", "))));
        }
        uploads.remove(&id).ok_or_else(no_such_upload)?
    };
    let parts = upload.parts;
    let joined = tokio::task::spawn_blocking(move || join(parts, &dir))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;
    let outcome = publish_upload(&state, &c, &uploader, upload.owner, joined).await?;
    published_response(&state, &c, outcome)
}

fn join(parts: Vec<Option<NamedTempFile>>, dir: &FilePath) -> std::io::Result<NamedTempFile> {
    let joined = temp_in(dir)?;
    for mut part in parts.into_iter().flatten() {
        part.rewind()?;
        copy(&mut part, &mut joined.as_file())?;
    }
    Ok(joined)
}

async fn abandon(
    State(state): State<Arc<AppState>>,
    Path((c, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let uploader = authenticate_publish(&state, &headers)?;
    let mut uploads = lock(&state.part_uploads);
    find(&mut uploads, &c, &id, &uploader)?;
    uploads.remove(&id);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Publisher;
    use crate::testutil::*;
    use axum::http::{Method, Request, header};
    use serde_json::json;

    const TOKEN: &str = "token-for-team-0001";
    const OTHER: &str = "token-for-other-001";
    const UPLOADS: &str = "/api/v2/communities/valheim/uploads";
    const PART: usize = 1 << 20;

    async fn server() -> TestServer {
        TestServer::new(
            |c| {
                c.max_upload_mb = 4;
                c.upload_part_mb = 1;
                c.publishers = vec![
                    Publisher { name: "team".into(), token: TOKEN.into(), owners: vec!["Team".into()] },
                    Publisher { name: "other".into(), token: OTHER.into(), owners: vec!["Team".into()] },
                ];
            },
            &[("valheim/Team-Old-1.0.0.zip", package_zip("Old", "1.0.0", &[]))],
        )
        .await
    }

    /// A package a little over two parts long. The filler does not repeat, or deflate would shrink it to nothing.
    fn big_zip(name: &str) -> Vec<u8> {
        let mut x = 1u32;
        let filler: Vec<u8> = std::iter::repeat_with(|| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .take(2 * PART + 5000)
        .collect();
        package_zip_with(&manifest(name, "1.0.0", &[]), &[("plugins/Mod.dll", &filler)])
    }

    async fn send(s: &TestServer, method: Method, uri: &str, token: &str, body: Vec<u8>) -> TestResponse {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json");
        s.send(req.body(Body::from(body)).unwrap()).await
    }

    async fn begin(s: &TestServer, query: &str, size: usize) -> TestResponse {
        send(s, Method::POST, &format!("{UPLOADS}{query}"), TOKEN, json!({ "size": size }).to_string().into()).await
    }

    async fn begin_id(s: &TestServer, size: usize) -> String {
        let res = begin(s, "?owner=Team", size).await;
        assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
        res.json()["id"].as_str().unwrap().to_string()
    }

    async fn put_part(s: &TestServer, id: &str, number: usize, bytes: &[u8]) -> TestResponse {
        send(s, Method::PUT, &format!("{UPLOADS}/{id}/parts/{number}"), TOKEN, bytes.to_vec()).await
    }

    async fn finish(s: &TestServer, id: &str) -> TestResponse {
        send(s, Method::POST, &format!("{UPLOADS}/{id}/finish"), TOKEN, Vec::new()).await
    }

    fn stored_parts(s: &TestServer) -> usize {
        std::fs::read_dir(dir(&s.data())).unwrap().count()
    }

    #[tokio::test]
    async fn parts_in_any_order_publish_the_same_zip() {
        let s = server().await;
        let zip = big_zip("Big");
        let started = begin(&s, "?owner=Team", zip.len()).await.json();
        assert_eq!((started["part_size"].as_u64(), started["part_count"].as_u64()), (Some(PART as u64), Some(3)));
        let id = started["id"].as_str().unwrap();

        let parts: Vec<&[u8]> = zip.chunks(PART).collect();
        assert_eq!(put_part(&s, id, 3, parts[2]).await.status, StatusCode::NO_CONTENT);
        assert_eq!(put_part(&s, id, 1, &vec![0; PART]).await.status, StatusCode::NO_CONTENT);
        let early = finish(&s, id).await;
        assert_eq!((early.status, early.json()), (StatusCode::CONFLICT, json!({"error": "parts not sent yet: 2"})));

        assert_eq!(put_part(&s, id, 1, parts[0]).await.status, StatusCode::NO_CONTENT, "sending a part again");
        assert_eq!(put_part(&s, id, 2, parts[1]).await.status, StatusCode::NO_CONTENT);
        let res = finish(&s, id).await;
        assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
        assert_eq!(res.json()["published"][0]["full_name"], "Team-Big-1.0.0");
        assert!(std::fs::read(s.packages().join("valheim/Team-Big-1.0.0.zip")).unwrap() == zip);
        assert!(s.leftovers("valheim").is_empty());
        assert_eq!(stored_parts(&s), 0);
        assert_eq!(finish(&s, id).await.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn refuses_before_any_part_is_sent() {
        let s = server().await;
        assert_eq!(begin(&s, "", 0).await.status, StatusCode::BAD_REQUEST);
        assert_eq!(begin(&s, "", 4 * PART).await.status, StatusCode::CREATED);
        let large = begin(&s, "", 4 * PART + 1).await;
        assert_eq!(large.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(large.json(), json!({"error": "uploads are limited to 4 MiB"}));
        let team = begin(&s, "?owner=Someone", 10).await;
        assert_eq!(team.status, StatusCode::FORBIDDEN);
        assert_eq!(team.json(), json!({"error": "this token may not publish for Someone"}));
        let size = || json!({"size": 10}).to_string().into_bytes();
        let unknown = send(&s, Method::POST, UPLOADS, "wrong-token-000000", size()).await;
        assert_eq!(unknown.status, StatusCode::UNAUTHORIZED);
        let community = send(&s, Method::POST, "/api/v2/communities/nope/uploads", TOKEN, size()).await;
        assert_eq!(community.status, StatusCode::NOT_FOUND);
        assert_eq!(send(&s, Method::POST, UPLOADS, TOKEN, b"{}".to_vec()).await.status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_part_must_be_its_exact_size() {
        let s = server().await;
        let id = begin_id(&s, PART + 10).await;
        for (number, len) in [(1, PART - 1), (1, PART + 1), (2, 9), (2, 11)] {
            let res = put_part(&s, &id, number, &vec![1; len]).await;
            assert_eq!(res.status, StatusCode::BAD_REQUEST, "part {number} of {len} bytes");
            assert!(res.text().contains("must be exactly"), "{}", res.text());
        }
        for number in [0, 3, usize::MAX] {
            assert_eq!(put_part(&s, &id, number, &[1; 10]).await.status, StatusCode::NOT_FOUND, "part {number}");
        }
        assert_eq!(stored_parts(&s), 0);
    }

    #[tokio::test]
    async fn only_whoever_started_an_upload_can_use_it() {
        let s = server().await;
        let id = begin_id(&s, 10).await;
        let uri = format!("{UPLOADS}/{id}");
        let (part, done) = (format!("{uri}/parts/1"), format!("{uri}/finish"));
        for (method, uri) in [(Method::PUT, &part), (Method::POST, &done), (Method::DELETE, &uri)] {
            assert_eq!(send(&s, method.clone(), uri, OTHER, vec![1; 10]).await.status, StatusCode::NOT_FOUND);
            assert_eq!(send(&s, method, uri, "wrong", vec![1; 10]).await.status, StatusCode::UNAUTHORIZED);
        }

        assert_eq!(put_part(&s, &id, 1, &[1; 10]).await.status, StatusCode::NO_CONTENT);
        assert_eq!(stored_parts(&s), 1);
        assert_eq!(send(&s, Method::DELETE, &uri, TOKEN, Vec::new()).await.status, StatusCode::NO_CONTENT);
        assert_eq!(stored_parts(&s), 0);
        assert_eq!(put_part(&s, &id, 1, &[1; 10]).await.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_refused_zip_leaves_nothing_behind() {
        let s = server().await;
        let taken = package_zip("Old", "1.0.0", &[]);
        for (zip, status) in [(taken, StatusCode::CONFLICT), (b"not a zip".to_vec(), StatusCode::UNPROCESSABLE_ENTITY)]
        {
            let id = begin_id(&s, zip.len()).await;
            assert_eq!(put_part(&s, &id, 1, &zip).await.status, StatusCode::NO_CONTENT);
            assert_eq!(finish(&s, &id).await.status, status);
        }
        assert!(s.leftovers("valheim").is_empty());
        assert_eq!(stored_parts(&s), 0);
    }

    #[tokio::test]
    async fn abandoned_uploads_are_dropped() {
        let s = server().await;
        let first = begin_id(&s, 10).await;
        put_part(&s, &first, 1, &[1; 10]).await;
        for _ in 0..MAX_OPEN {
            begin_id(&s, 10).await;
        }
        assert_eq!(lock(&s.state.part_uploads).len(), MAX_OPEN);
        assert_eq!(stored_parts(&s), 0, "the oldest went, with its part");

        drop_idle(&s.state);
        assert_eq!(lock(&s.state.part_uploads).len(), MAX_OPEN);
        let Some(long_ago) = Instant::now().checked_sub(IDLE) else { return };
        lock(&s.state.part_uploads).values_mut().for_each(|u| u.last_used = long_ago);
        drop_idle(&s.state);
        assert!(lock(&s.state.part_uploads).is_empty());

        std::fs::write(dir(&s.data()).join("left-by-a-killed-server.tmp"), b"x").unwrap();
        reset_dir(&s.data()).unwrap();
        assert_eq!(stored_parts(&s), 0);
    }
}
