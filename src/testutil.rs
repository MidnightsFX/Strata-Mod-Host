//! Test helpers: package zips built in memory and a server over a temporary folder.

use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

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

use crate::auth::oauth::OAuthEndpoints;
use crate::auth::{Endpoints, SESSION_COOKIE, hash_secret, random_secret};
use crate::config::{AuthConfig, Config, EmailConfig, PasswordAuth, SteamAuth};
use crate::db::{NewAccount, UserState};
use crate::email::{Mail, Mailer};
use crate::server::{AppState, Services, router};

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
    mails: Arc<Mutex<Vec<Mail>>>,
}

/// A signed-in browser: the session cookie and the CSRF token its forms carry.
pub struct Session {
    pub user_id: i64,
    pub cookie: String,
    pub csrf: String,
}

/// The identity of the first account `TestServer::account` creates, for listing it under `admins`.
pub const FIRST_ACCOUNT_KEY: &str = "steam:76561198000000000";

/// Steam and password sign-in on, with mail kept in memory.
pub fn accounts_on(config: &mut Config) {
    config.auth = AuthConfig {
        steam: Some(SteamAuth { enabled: true, api_key: String::new() }),
        password: Some(PasswordAuth { enabled: true }),
        ..AuthConfig::default()
    };
    config.email = Some(EmailConfig { smtp_url: String::new(), from: "Strata Mod Host <mods@modhost.test>".into() });
}

/// Stands in for Steam, Discord and GitHub on a local port. Steam answers `is_valid:<steam_valid>`;
/// the OAuth providers accept the code `good` and then report the account ids below.
pub struct MockProviders {
    pub base: String,
    pub steam_valid: Arc<std::sync::atomic::AtomicBool>,
}

pub const DISCORD_ID: &str = "80351110224678912";
pub const GITHUB_ID: u64 = 583231;

impl MockProviders {
    pub async fn start() -> MockProviders {
        use axum::Json;
        use axum::extract::Form;
        use axum::routing::{get, post};
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicBool, Ordering};

        let steam_valid = Arc::new(AtomicBool::new(true));
        let valid = steam_valid.clone();
        let check = move |Form(f): Form<HashMap<String, String>>| {
            let ok = valid.load(Ordering::SeqCst)
                && f.get("openid.mode").map(String::as_str) == Some("check_authentication");
            async move { format!("ns:http://specs.openid.net/auth/2.0\nis_valid:{ok}\n") }
        };
        let token = |Form(f): Form<HashMap<String, String>>| async move {
            if f.get("code").map(String::as_str) == Some("good")
                && f.get("client_secret").map(String::as_str) == Some("secret")
            {
                Ok(Json(json!({"access_token": "access", "token_type": "Bearer"})))
            } else {
                Err(StatusCode::BAD_REQUEST)
            }
        };
        let authorized = |headers: &HeaderMap| headers.get("authorization").is_some_and(|v| v == "Bearer access");
        let app = Router::new()
            .route("/openid/login", post(check))
            .route("/discord/token", post(token))
            .route("/github/token", post(token))
            .route(
                "/discord/user",
                get(move |headers: HeaderMap| async move {
                    if !authorized(&headers) {
                        return Err(StatusCode::UNAUTHORIZED);
                    }
                    Ok(Json(json!({"id": DISCORD_ID, "username": "nelly", "global_name": "Nelly"})))
                }),
            )
            .route(
                "/github/user",
                get(move |headers: HeaderMap| async move {
                    if !authorized(&headers) {
                        return Err(StatusCode::UNAUTHORIZED);
                    }
                    Ok(Json(json!({"id": GITHUB_ID, "login": "octocat"})))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        MockProviders { base, steam_valid }
    }

    pub fn endpoints(&self) -> Endpoints {
        let b = &self.base;
        let oauth = |p: &str| OAuthEndpoints {
            authorize: format!("{b}/{p}/authorize"),
            token: format!("{b}/{p}/token"),
            user: format!("{b}/{p}/user"),
        };
        Endpoints {
            steam_login: format!("{b}/openid/login"),
            steam_api: format!("{b}/steam-api"),
            discord: oauth("discord"),
            github: oauth("github"),
            github_api: format!("{b}/github-api"),
            steam_cdn: format!("{b}/steam-cdn"),
            steam_store_assets: format!("{b}/steam-store-assets"),
        }
    }
}

/// A multipart form body, fields in order, and its content type.
pub fn multipart(fields: &[(&str, &str)], file: Option<(&str, &[u8])>) -> (String, Vec<u8>) {
    let boundary = "strata-mod-host-test-boundary";
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").bytes(),
        );
    }
    if let Some((file_name, bytes)) = file {
        body.extend(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\n\
                 Content-Type: application/zip\r\n\r\n"
            )
            .bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend(b"\r\n");
    }
    body.extend(format!("--{boundary}--\r\n").bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// The first link in `text` that starts with `prefix`.
pub fn link(text: &str, prefix: &str) -> String {
    let start = text.find(prefix).unwrap_or_else(|| panic!("no {prefix} link in {text}"));
    text[start..].split_whitespace().next().unwrap().to_string()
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
        TestServer::with_endpoints(edit, files, Endpoints::default()).await
    }

    pub async fn with_endpoints(
        edit: impl FnOnce(&mut Config),
        files: &[(&str, Vec<u8>)],
        endpoints: Endpoints,
    ) -> TestServer {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config {
            public_url: "http://modhost.test".into(),
            packages_dir: dir.path().join("packages"),
            data_dir: dir.path().join("data"),
            ..Config::default()
        };
        edit(&mut config);
        let mails = Arc::new(Mutex::new(Vec::new()));
        let services = Services { mailer: Mailer::Memory(mails.clone()), endpoints };
        let state = AppState::with_services(config, services).unwrap();
        let server = TestServer { router: router(state.clone()), state, dir, mails };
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

    pub fn mails(&self) -> Vec<Mail> {
        self.mails.lock().unwrap().clone()
    }

    pub fn last_mail_to(&self, to: &str) -> Mail {
        self.mails().into_iter().rev().find(|m| m.to == to).unwrap_or_else(|| panic!("no mail to {to}"))
    }

    /// Creates an account straight in the database, signed in with a Steam identity.
    pub fn account(&self, username: &str, state: UserState) -> Session {
        let key = format!("steam:{}", 76561198000000000u64 + self.state.db.users().unwrap().len() as u64);
        let user = self
            .state
            .db
            .create_account(&NewAccount {
                username,
                state,
                key: &key,
                display: username,
                password_hash: None,
                invite_hash: None,
            })
            .unwrap_or_else(|_| panic!("creating {username}"));
        self.session(user.id)
    }

    pub fn session(&self, user_id: i64) -> Session {
        let (secret, csrf) = (random_secret(), random_secret());
        self.state.db.create_session(&hash_secret(&secret), user_id, &csrf, crate::db::now() + 3600).unwrap();
        Session { user_id, cookie: format!("{SESSION_COOKIE}={secret}"), csrf }
    }

    pub async fn get_as(&self, uri: &str, session: &Session) -> TestResponse {
        self.get_with(uri, &[("cookie", &session.cookie)]).await
    }

    pub async fn post_multipart(
        &self,
        uri: &str,
        session: &Session,
        (content_type, body): (String, Vec<u8>),
    ) -> TestResponse {
        let req = Request::post(uri)
            .header("content-type", content_type)
            .header("origin", self.state.urls.origin())
            .header("cookie", &session.cookie)
            .body(Body::from(body))
            .unwrap();
        self.send(req).await
    }

    pub async fn publish_with_token(&self, community: &str, token: &str, zip: Vec<u8>) -> TestResponse {
        let req = Request::post(format!("/api/v2/communities/{community}/packages"))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(zip))
            .unwrap();
        self.send(req).await
    }

    /// Hidden files left in a community folder, such as half-received uploads.
    pub fn leftovers(&self, community: &str) -> Vec<String> {
        std::fs::read_dir(self.packages().join(community))
            .map(|d| {
                d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .filter(|n| n.starts_with('.'))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Posts a form the way a browser on this site does: same Origin, and the session's CSRF token.
    pub async fn post_form(&self, uri: &str, session: Option<&Session>, fields: &[(&str, &str)]) -> TestResponse {
        let mut all: Vec<(&str, &str)> = Vec::new();
        if let Some(s) = session {
            all.push(("csrf", &s.csrf));
        }
        all.extend_from_slice(fields);
        let mut req = Request::post(uri)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("origin", self.state.urls.origin());
        if let Some(s) = session {
            req = req.header("cookie", &s.cookie);
        }
        self.send(req.body(Body::from(serde_urlencoded::to_string(&all).unwrap())).unwrap()).await
    }
}

impl TestResponse {
    pub fn location(&self) -> &str {
        self.headers.get("location").map(|v| v.to_str().unwrap()).unwrap_or("")
    }

    /// The `name=value` of a cookie this response sets.
    pub fn cookie(&self, name: &str) -> Option<String> {
        self.set_cookie(name).map(|c| c.split(';').next().unwrap().to_string())
    }

    pub fn set_cookie(&self, name: &str) -> Option<String> {
        self.headers
            .get_all("set-cookie")
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .find(|c| c.starts_with(&format!("{name}=")))
    }
}
