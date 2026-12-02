//! Test helpers: package zips built in memory and a server over a temporary folder.

use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use bytes::Bytes;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use crate::config::Config;
use crate::server::{AppState, router};

/// Enough of a PNG for the IHDR size check.
pub fn png(width: u32, height: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
    b.extend(13u32.to_be_bytes());
    b.extend(b"IHDR");
    b.extend(width.to_be_bytes());
    b.extend(height.to_be_bytes());
    b.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    b
}

pub fn manifest(name: &str, version: &str, dependencies: &[&str]) -> String {
    manifest_with(name, version, json!({"dependencies": dependencies}))
}

pub fn manifest_with(name: &str, version: &str, extra: Value) -> String {
    let mut m = json!({
        "name": name,
        "version_number": version,
        "website_url": "https://example.com",
        "description": format!("{name} for tests."),
        "dependencies": []
    });
    for (k, v) in extra.as_object().unwrap() {
        m[k] = v.clone();
    }
    m.to_string()
}

pub fn zip_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in files {
        w.start_file(*name, SimpleFileOptions::default()).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

pub fn package_zip(name: &str, version: &str, dependencies: &[&str]) -> Vec<u8> {
    package_zip_with(&manifest(name, version, dependencies), &[])
}

/// A package with `manifest_json`; entries in `files` replace or add to the defaults.
pub fn package_zip_with(manifest_json: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let name = serde_json::from_str::<Value>(manifest_json).unwrap()["name"].as_str().unwrap().to_string();
    let icon = png(256, 256);
    let readme = format!("# {name}");
    let mut all: Vec<(&str, &[u8])> = vec![
        ("manifest.json", manifest_json.as_bytes()),
        ("icon.png", &icon),
        ("README.md", readme.as_bytes()),
        ("plugins/Mod.dll", b"MZ"),
    ];
    for (n, d) in files {
        all.retain(|(existing, _)| existing != n);
        all.push((n, d));
    }
    zip_bytes(&all)
}

pub fn gunzip(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes).read_to_end(&mut out).unwrap();
    out
}

pub struct TestServer {
    dir: TempDir,
    pub state: Arc<AppState>,
    router: Router,
}

pub struct TestResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl TestResponse {
    pub fn json(&self) -> Value {
        self.json_as()
    }

    pub fn json_as<T: serde::de::DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.text()))
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl TestServer {
    /// `files` are paths relative to the packages folder.
    pub async fn new(edit: impl FnOnce(&mut Config), files: &[(&str, Vec<u8>)]) -> TestServer {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config {
            public_url: "http://modhost.test".into(),
            packages_dir: dir.path().join("packages"),
            data_dir: dir.path().join("data"),
            ..Config::default()
        };
        edit(&mut config);
        let state = AppState::new(config).unwrap();
        let server = TestServer { router: router(state.clone()), state, dir };
        for (path, bytes) in files {
            server.write(path, bytes);
        }
        server.rescan().await;
        server
    }

    pub fn packages(&self) -> PathBuf {
        self.dir.path().join("packages")
    }

    pub fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    pub fn write(&self, relative: &str, bytes: &[u8]) {
        let path = self.packages().join(relative);
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new("."))).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    pub async fn rescan(&self) {
        self.state.rescan().await;
    }

    pub async fn get(&self, uri: &str) -> TestResponse {
        self.get_with(uri, &[]).await
    }

    pub async fn get_with(&self, uri: &str, headers: &[(&str, &str)]) -> TestResponse {
        let mut req = Request::get(uri);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        self.send(req.body(Body::empty()).unwrap()).await
    }

    pub async fn send(&self, req: Request<Body>) -> TestResponse {
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        TestResponse { status, headers, body }
    }
}
