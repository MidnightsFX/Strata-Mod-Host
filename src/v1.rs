//! The v1 package listing in its exact standard shape, so any mod manager that reads v1 listings can
//! read a community: a gzipped index of chunk URLs, gzipped chunks, and the plain `/api/v1/package/`
//! list. As those mod managers expect, the gzip bytes are the body itself (`application/octet-stream`),
//! not a `Content-Encoding`.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use bytes::Bytes;
use serde::Serialize;

use crate::index::{Package, v1_date};
use crate::server::AppState;
use crate::urls::Urls;

#[derive(Serialize)]
struct V1Package<'a> {
    name: &'a str,
    full_name: &'a str,
    owner: &'a str,
    package_url: String,
    donation_link: Option<&'a str>,
    date_created: String,
    date_updated: String,
    uuid4: String,
    rating_score: u64,
    is_pinned: bool,
    is_deprecated: bool,
    has_nsfw_content: bool,
    categories: &'a [String],
    versions: Vec<V1Version<'a>>,
}

#[derive(Serialize)]
struct V1Version<'a> {
    name: &'a str,
    full_name: &'a str,
    description: &'a str,
    icon: String,
    version_number: &'a str,
    dependencies: &'a [String],
    download_url: String,
    downloads: u64,
    date_created: String,
    website_url: &'a str,
    is_active: bool,
    uuid4: String,
    file_size: u64,
}

pub fn package_json(community: &str, p: &Package, likes: u64, urls: &Urls) -> Vec<u8> {
    let versions = p
        .versions
        .iter()
        .map(|v| {
            let m = v.file.manifest();
            V1Version {
                name: &m.name,
                full_name: &v.full_name,
                description: &m.description,
                icon: urls.icon(community, &p.owner, &p.name, &m.version_number),
                version_number: &m.version_number,
                dependencies: &m.dependencies,
                download_url: urls.download(community, &p.owner, &p.name, &m.version_number),
                downloads: v.downloads,
                date_created: v1_date(v.date_created),
                website_url: &m.website_url,
                is_active: true,
                uuid4: v.uuid.to_string(),
                file_size: v.file.file_size,
            }
        })
        .collect();
    let package = V1Package {
        name: &p.name,
        full_name: &p.full_name,
        owner: &p.owner,
        package_url: urls.package_page(community, &p.owner, &p.name),
        donation_link: p.donation_link.as_deref(),
        date_created: v1_date(p.date_created),
        date_updated: v1_date(p.date_updated),
        uuid4: p.uuid.to_string(),
        rating_score: likes,
        is_pinned: p.pinned,
        is_deprecated: p.deprecated,
        has_nsfw_content: p.nsfw,
        categories: &p.categories,
        versions,
    };
    serde_json::to_vec(&package).expect("listing serializes")
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/c/{community}/api/v1/package-listing-index/", get(listing_index))
        .route("/c/{community}/api/v1/package-listing-chunk/{hash}/", get(listing_chunk))
        .route("/c/{community}/api/v1/package/", get(package_list))
}

const GZIP_BODY: &str = "application/octet-stream";
const REVALIDATE: &str = "public, max-age=0";

async fn listing_index(State(state): State<Arc<AppState>>, Path(c): Path<String>, headers: HeaderMap) -> Response {
    let index = state.index();
    match index.community(&c).filter(|c| c.serves_packages) {
        Some(community) => {
            conditional(&headers, community.last_modified, GZIP_BODY, community.v1_index.clone(), REVALIDATE)
        }
        None => not_found(),
    }
}

async fn listing_chunk(
    State(state): State<Arc<AppState>>,
    Path((c, hash)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let index = state.index();
    match index.chunk(&c, &hash) {
        // Chunk URLs are content-addressed, so a chunk never changes.
        Some(chunk) => conditional(
            &headers,
            chunk.last_modified,
            GZIP_BODY,
            chunk.bytes.clone(),
            "public, max-age=31536000, immutable",
        ),
        None => not_found(),
    }
}

async fn package_list(State(state): State<Arc<AppState>>, Path(c): Path<String>, headers: HeaderMap) -> Response {
    let index = state.index();
    match index.community(&c).filter(|c| c.serves_packages) {
        Some(community) => {
            conditional(&headers, community.last_modified, "application/json", community.v1_json.clone(), REVALIDATE)
        }
        None => not_found(),
    }
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, Json(serde_json::json!({"detail": "Not found."}))).into_response()
}

fn conditional(
    headers: &HeaderMap,
    last_modified: SystemTime,
    content_type: &'static str,
    body: Bytes,
    cache_control: &'static str,
) -> Response {
    let validators = [
        (header::LAST_MODIFIED, httpdate::fmt_http_date(last_modified)),
        (header::CACHE_CONTROL, cache_control.to_string()),
    ];
    if not_modified(headers, last_modified) {
        return (StatusCode::NOT_MODIFIED, validators).into_response();
    }
    (validators, [(header::CONTENT_TYPE, content_type)], body).into_response()
}

fn not_modified(headers: &HeaderMap, last_modified: SystemTime) -> bool {
    let since = headers
        .get(header::IF_MODIFIED_SINCE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| httpdate::parse_http_date(v).ok());
    // HTTP dates only carry whole seconds.
    let secs = |t: SystemTime| t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    since.is_some_and(|since| secs(last_modified) <= secs(since))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use serde_json::Value;
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Duration;

    fn type_name(v: &Value) -> &'static str {
        match v {
            Value::Null => "null",
            Value::Bool(_) => "bool",
            Value::Number(n) if n.is_i64() || n.is_u64() => "int",
            Value::Number(_) => "float",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        }
    }

    /// Key order of the first object, and every JSON type seen per key across all objects.
    fn shape<'a>(objects: impl Iterator<Item = &'a Value>) -> (Vec<String>, BTreeMap<String, BTreeSet<&'static str>>) {
        let mut order = None;
        let mut types: BTreeMap<String, BTreeSet<&'static str>> = BTreeMap::new();
        for o in objects {
            let map = o.as_object().unwrap();
            let keys: Vec<String> = map.keys().cloned().collect();
            assert_eq!(order.get_or_insert_with(|| keys.clone()), &keys, "key order differs between objects");
            for (k, v) in map {
                types.entry(k.clone()).or_default().insert(type_name(v));
            }
        }
        (order.unwrap(), types)
    }

    #[tokio::test]
    async fn listing_matches_reference_shape() {
        let fixture: Value = serde_json::from_str(include_str!("../tests/fixtures/v1_listing_sample.json")).unwrap();
        let server = TestServer::new(
            |_| {},
            &[
                ("valheim/Team-Plain-1.0.0.zip", package_zip("Plain", "1.0.0", &[])),
                ("valheim/Team-Plain-1.1.0.zip", package_zip("Plain", "1.1.0", &["Team-Other-1.0.0"])),
                ("valheim/Team-Other-1.0.0.zip", package_zip("Other", "1.0.0", &[])),
                (
                    "valheim/packages.yaml",
                    b"Team-Plain:\n  categories: [Tools]\n  donation_link: https://example.com/give\n".to_vec(),
                ),
            ],
        )
        .await;
        let ours: Value = server.get("/c/valheim/api/v1/package/").await.json();

        let theirs_packages = fixture.as_array().unwrap();
        let ours_packages = ours.as_array().unwrap();
        let (their_keys, their_types) = shape(theirs_packages.iter());
        let (our_keys, our_types) = shape(ours_packages.iter());
        assert_eq!(our_keys, their_keys);
        for (key, types) in &our_types {
            assert!(
                types.is_subset(&their_types[key]),
                "package.{key}: ours {types:?}, reference {:?}",
                their_types[key]
            );
        }
        assert_eq!(our_types["donation_link"], BTreeSet::from(["null", "string"]));

        let their_versions = theirs_packages.iter().flat_map(|p| p["versions"].as_array().unwrap());
        let our_versions = ours_packages.iter().flat_map(|p| p["versions"].as_array().unwrap());
        let (their_keys, their_types) = shape(their_versions);
        let (our_keys, our_types) = shape(our_versions);
        assert_eq!(our_keys, their_keys);
        for (key, types) in &our_types {
            assert!(
                types.is_subset(&their_types[key]),
                "version.{key}: ours {types:?}, reference {:?}",
                their_types[key]
            );
        }

        let plain = ours_packages.iter().find(|p| p["name"] == "Plain").unwrap();
        let date = plain["date_updated"].as_str().unwrap();
        assert!(date.ends_with("+00:00") && date.len() == "2021-02-14T18:07:34.498403+00:00".len(), "{date}");
        assert_eq!(plain["versions"][0]["version_number"], "1.1.0");
        assert_eq!(plain["versions"][0]["dependencies"][0], "Team-Other-1.0.0");
        assert_eq!(plain["categories"][0], "Tools");
        assert_eq!(plain["package_url"], "http://modhost.test/c/valheim/p/Team/Plain/");
        assert_eq!(
            plain["versions"][0]["download_url"],
            "http://modhost.test/api/v2/communities/valheim/packages/Team/Plain/1.1.0/download"
        );
        let text = server.get("/c/valheim/api/v1/package/").await.text();
        assert!(!text.contains("incompatibilities") && !text.contains("load_priority"));
    }

    #[tokio::test]
    async fn gzip_chunks_cover_the_listing() {
        let files: Vec<(String, Vec<u8>)> =
            (0..5).map(|i| (format!("v/Team-M{i}-1.0.0.zip"), package_zip(&format!("M{i}"), "1.0.0", &[]))).collect();
        let files: Vec<(&str, Vec<u8>)> = files.iter().map(|(n, b)| (n.as_str(), b.clone())).collect();
        let server = TestServer::new(|c| c.listing_chunk_size = 2, &files).await;

        let res = server.get("/c/v/api/v1/package-listing-index/").await;
        assert_eq!(res.status, StatusCode::OK);
        assert_eq!(res.headers[header::CONTENT_TYPE], "application/octet-stream");
        assert!(res.headers.get(header::CONTENT_ENCODING).is_none());
        let urls: Vec<String> = serde_json::from_slice(&gunzip(&res.body)).unwrap();
        assert_eq!(urls.len(), 3);

        let mut combined = Vec::new();
        for url in &urls {
            let path = url.strip_prefix("http://modhost.test").expect("absolute URL on the public base");
            let res = server.get(path).await;
            assert_eq!(res.status, StatusCode::OK, "{path}");
            assert_eq!(res.headers[header::CONTENT_TYPE], "application/octet-stream");
            let chunk: Vec<Value> = serde_json::from_slice(&gunzip(&res.body)).unwrap();
            assert!(chunk.len() <= 2);
            combined.extend(chunk);
        }
        let plain: Vec<Value> = server.get("/c/v/api/v1/package/").await.json_as();
        assert_eq!(combined, plain);

        // A rebuild keeps the previous chunks reachable, but not the ones before them.
        let index_urls = async || -> Vec<String> {
            let res = server.get("/c/v/api/v1/package-listing-index/").await;
            serde_json::from_slice(&gunzip(&res.body)).unwrap()
        };
        let path = |url: &String| url.strip_prefix("http://modhost.test").unwrap().to_string();
        server.write("v/Team-New-1.0.0.zip", &package_zip("New", "1.0.0", &[]));
        server.rescan().await;
        let second = index_urls().await;
        assert!(urls.iter().all(|u| !second.contains(u)), "every chunk changed");
        for url in &urls {
            assert_eq!(server.get(&path(url)).await.status, StatusCode::OK);
        }
        std::fs::remove_file(server.packages().join("v/Team-M0-1.0.0.zip")).unwrap();
        server.rescan().await;
        let third = index_urls().await;
        let dropped: Vec<&String> = urls.iter().filter(|u| !third.contains(u)).collect();
        assert!(!dropped.is_empty());
        for url in dropped {
            assert_eq!(server.get(&path(url)).await.status, StatusCode::NOT_FOUND);
        }
        assert_eq!(server.get("/c/nope/api/v1/package-listing-index/").await.json()["detail"], "Not found.");
    }

    #[tokio::test]
    async fn if_modified_since() {
        let server = TestServer::new(|_| {}, &[("v/Team-M-1.0.0.zip", package_zip("M", "1.0.0", &[]))]).await;
        let first = server.get("/c/v/api/v1/package-listing-index/").await;
        let last_modified = first.headers[header::LAST_MODIFIED].to_str().unwrap().to_string();
        let lm = httpdate::parse_http_date(&last_modified).unwrap();
        let later = httpdate::fmt_http_date(lm + Duration::from_secs(60));
        let earlier = httpdate::fmt_http_date(lm - Duration::from_secs(1));

        for path in ["/c/v/api/v1/package-listing-index/", "/c/v/api/v1/package/"] {
            for (since, expected) in [
                (last_modified.as_str(), StatusCode::NOT_MODIFIED),
                (later.as_str(), StatusCode::NOT_MODIFIED),
                (earlier.as_str(), StatusCode::OK),
                ("yesterday", StatusCode::OK),
            ] {
                let res = server.get_with(path, &[("if-modified-since", since)]).await;
                assert_eq!(res.status, expected, "{path} since {since}");
                if expected == StatusCode::NOT_MODIFIED {
                    assert!(res.body.is_empty());
                    assert_eq!(res.headers[header::LAST_MODIFIED], last_modified.as_str());
                }
            }
        }

        // A rebuild that leaves the listing as it was keeps its Last-Modified.
        let before = Arc::as_ptr(&server.state.index());
        server.write("v/broken.zip", b"not a zip");
        server.rescan().await;
        assert_ne!(before, Arc::as_ptr(&server.state.index()), "the new file caused a rebuild");
        let again = server.get("/c/v/api/v1/package-listing-index/").await;
        assert_eq!(again.headers[header::LAST_MODIFIED], last_modified.as_str());
    }
}
