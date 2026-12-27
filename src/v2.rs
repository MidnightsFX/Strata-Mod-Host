//! The server's own API: everything is scoped to a community, packages can be fetched exactly
//! (one at a time or many in one call), and version history is included on request.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::index::{Community, Index, Package, PackageVersion, Search, Sort, api_date, slugify};
use crate::manifest::PackageRef;
use crate::modpacks::PackRules;
use crate::publish;
use crate::server::AppState;
use crate::urls::Urls;

const MAX_PER_PAGE: usize = 500;
const MAX_LOOKUP_IDS: usize = 1000;

pub fn routes() -> Router<Arc<AppState>> {
    let version = "/api/v2/communities/{c}/packages/{owner}/{name}/{version}";
    Router::new()
        .route("/api/v2/communities", get(communities))
        .route("/api/v2/communities/{c}", get(community))
        .route(
            "/api/v2/communities/{c}/packages",
            get(list_packages).post(publish::publish).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/v2/communities/{c}/packages/lookup", post(lookup))
        .route("/api/v2/current-user", get(publish::current_user))
        .route("/api/v2/communities/{c}/packages/{owner}/{name}", get(package))
        .route(version, get(version_detail))
        .route(&format!("{version}/readme"), get(readme))
        .route(&format!("{version}/changelog"), get(changelog))
        .route(&format!("{version}/download"), get(download))
        .route(&format!("{version}/icon"), get(icon))
}

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
    files: Vec<FileError>,
}

#[derive(Debug, Serialize)]
pub struct FileError {
    pub file: String,
    pub error: String,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> ApiError {
        ApiError { status, message: message.into(), files: Vec::new() }
    }

    pub fn bad_request(message: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn not_found(message: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::NOT_FOUND, message)
    }

    pub fn internal(error: impl std::fmt::Display) -> ApiError {
        tracing::error!("{error}");
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    }

    pub fn with_files(mut self, files: Vec<FileError>) -> ApiError {
        self.files = files;
        self
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn files(&self) -> &[FileError] {
        &self.files
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct Body {
            error: String,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            files: Vec<FileError>,
        }
        (self.status, Json(Body { error: self.message, files: self.files })).into_response()
    }
}

#[derive(Serialize)]
struct CommunityOut<'a> {
    identifier: &'a str,
    name: &'a str,
    discord_url: Option<&'a str>,
    wiki_url: Option<&'a str>,
    package_count: usize,
    categories: Vec<CommunityCategory<'a>>,
    listing_url: String,
    packages_url: String,
    packages: bool,
    modpacks: &'a PackRules,
    strata_modpacks: bool,
    nexus_domain: Option<&'a str>,
    steam_app_id: Option<u32>,
}

#[derive(Serialize)]
struct CommunityCategory<'a> {
    name: &'a str,
    slug: &'a str,
    package_count: usize,
}

#[derive(Serialize)]
struct CategoryOut<'a> {
    name: &'a str,
    slug: String,
}

#[derive(Serialize)]
pub struct PackageOut<'a> {
    namespace: &'a str,
    name: &'a str,
    full_name: &'a str,
    community: &'a str,
    categories: Vec<CategoryOut<'a>>,
    is_pinned: bool,
    is_deprecated: bool,
    has_nsfw_content: bool,
    donation_link: Option<&'a str>,
    date_created: String,
    date_updated: String,
    total_downloads: u64,
    likes: u64,
    package_url: String,
    latest: VersionOut<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    versions: Option<Vec<VersionOut<'a>>>,
}

#[derive(Serialize)]
pub struct VersionOut<'a> {
    namespace: &'a str,
    name: &'a str,
    version_number: &'a str,
    full_name: &'a str,
    description: &'a str,
    website_url: &'a str,
    dependencies: &'a [String],
    incompatibilities: &'a [String],
    load_priority: Option<i32>,
    icon_url: String,
    download_url: String,
    readme_url: String,
    changelog_url: Option<String>,
    file_size: u64,
    downloads: u64,
    date_created: String,
}

fn community_out<'a>(urls: &Urls, c: &'a Community) -> CommunityOut<'a> {
    CommunityOut {
        identifier: &c.id,
        name: &c.name,
        discord_url: c.discord_url.as_deref(),
        wiki_url: c.wiki_url.as_deref(),
        package_count: c.packages.len(),
        categories: c
            .categories
            .iter()
            .map(|cat| CommunityCategory { name: &cat.name, slug: &cat.slug, package_count: cat.package_count })
            .collect(),
        listing_url: urls.listing_index(&c.id),
        packages_url: urls.packages_api(&c.id),
        packages: c.serves_packages,
        modpacks: &c.modpacks,
        strata_modpacks: c.strata_modpacks,
        nexus_domain: c.nexus_domain.as_deref(),
        steam_app_id: c.steam_app_id,
    }
}

pub fn package_out<'a>(urls: &Urls, community: &'a str, p: &'a Package, likes: u64, history: bool) -> PackageOut<'a> {
    PackageOut {
        namespace: &p.owner,
        name: &p.name,
        full_name: &p.full_name,
        community,
        categories: p.categories.iter().map(|name| CategoryOut { name, slug: slugify(name) }).collect(),
        is_pinned: p.pinned,
        is_deprecated: p.deprecated,
        has_nsfw_content: p.nsfw,
        donation_link: p.donation_link.as_deref(),
        date_created: api_date(p.date_created),
        date_updated: api_date(p.date_updated),
        total_downloads: p.total_downloads,
        likes,
        package_url: urls.package_page(community, &p.owner, &p.name),
        latest: version_out(urls, community, p, p.latest()),
        versions: history.then(|| p.versions.iter().map(|v| version_out(urls, community, p, v)).collect()),
    }
}

pub fn version_out<'a>(urls: &Urls, community: &str, p: &'a Package, v: &'a PackageVersion) -> VersionOut<'a> {
    let m = v.file.manifest();
    let (owner, name, version) = (p.owner.as_str(), p.name.as_str(), m.version_number.as_str());
    VersionOut {
        namespace: owner,
        name,
        version_number: version,
        full_name: &v.full_name,
        description: &m.description,
        website_url: &m.website_url,
        dependencies: &m.dependencies,
        incompatibilities: &m.incompatibilities,
        load_priority: m.load_priority,
        icon_url: urls.icon(community, owner, name, version),
        download_url: urls.download(community, owner, name, version),
        readme_url: urls.readme(community, owner, name, version),
        changelog_url: v.file.contents.changelog.as_ref().map(|_| urls.changelog(community, owner, name, version)),
        file_size: v.file.file_size,
        downloads: v.downloads,
        date_created: api_date(v.date_created),
    }
}

pub fn find_community<'a>(index: &'a Index, c: &str) -> Result<&'a Community, ApiError> {
    index.community(c).ok_or_else(|| ApiError::not_found(format!("there is no community {c:?}")))
}

pub fn find_package<'a>(community: &'a Community, owner: &str, name: &str) -> Result<&'a Package, ApiError> {
    community
        .package(owner, name)
        .ok_or_else(|| ApiError::not_found(format!("{} has no package {owner}-{name}", community.id)))
}

fn find_version<'a>(p: &'a Package, version: &str) -> Result<&'a PackageVersion, ApiError> {
    p.version(version).ok_or_else(|| ApiError::not_found(format!("{} has no version {version}", p.full_name)))
}

async fn communities(State(state): State<Arc<AppState>>) -> Response {
    #[derive(Serialize)]
    struct Out<'a> {
        communities: Vec<CommunityOut<'a>>,
    }
    let index = state.index();
    Json(Out { communities: index.communities.iter().map(|c| community_out(&state.urls, c)).collect() }).into_response()
}

async fn community(State(state): State<Arc<AppState>>, Path(c): Path<String>) -> Result<Response, ApiError> {
    let index = state.index();
    let community = find_community(&index, &c)?;
    Ok(Json(community_out(&state.urls, community)).into_response())
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    q: String,
    category: Option<String>,
    #[serde(default)]
    sort: Sort,
    page: Option<usize>,
    per_page: Option<usize>,
    #[serde(default)]
    history: bool,
}

async fn list_packages(
    State(state): State<Arc<AppState>>,
    Path(c): Path<String>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(query) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let page = query.page.unwrap_or(1);
    let per_page = query.per_page.unwrap_or(50);
    if page == 0 || per_page == 0 || per_page > MAX_PER_PAGE {
        return Err(ApiError::bad_request(format!("page starts at 1 and per_page is 1 to {MAX_PER_PAGE}")));
    }
    let index = state.index();
    let community = find_community(&index, &c)?;
    let (total, hits) = community.search(&Search {
        q: &query.q,
        category: query.category.as_deref().filter(|s| !s.is_empty()),
        sort: query.sort,
        page,
        per_page,
    });

    #[derive(Serialize)]
    struct Out<'a> {
        community: &'a str,
        total: usize,
        page: usize,
        per_page: usize,
        packages: Vec<PackageOut<'a>>,
    }
    let likes = state.db.like_counts(&community.id).map_err(ApiError::internal)?;
    let packages = hits
        .into_iter()
        .map(|p| package_out(&state.urls, &community.id, p, like_count(&likes, p), query.history))
        .collect();
    Ok(Json(Out { community: &community.id, total, page, per_page, packages }).into_response())
}

#[derive(Deserialize)]
struct HistoryQuery {
    #[serde(default)]
    history: bool,
}

async fn package(
    State(state): State<Arc<AppState>>,
    Path((c, owner, name)): Path<(String, String, String)>,
    query: Result<Query<HistoryQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(query) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let index = state.index();
    let community = find_community(&index, &c)?;
    let p = find_package(community, &owner, &name)?;
    let (_, likes) = state.db.likes(&community.id, &p.full_name, None).map_err(ApiError::internal)?;
    Ok(Json(package_out(&state.urls, &community.id, p, likes, query.history)).into_response())
}

fn like_count(likes: &HashMap<String, u64>, p: &Package) -> u64 {
    likes.get(&p.full_name).copied().unwrap_or(0)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LookupBody {
    ids: Vec<String>,
    #[serde(default)]
    history: bool,
}

async fn lookup(
    State(state): State<Arc<AppState>>,
    Path(c): Path<String>,
    body: Result<Json<LookupBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
    if body.ids.len() > MAX_LOOKUP_IDS {
        return Err(ApiError::bad_request(format!("at most {MAX_LOOKUP_IDS} ids per lookup")));
    }
    let index = state.index();
    let community = find_community(&index, &c)?;
    let likes = state.db.like_counts(&community.id).map_err(ApiError::internal)?;

    #[derive(Serialize)]
    struct Found<'a> {
        id: &'a str,
        package: PackageOut<'a>,
        #[serde(skip_serializing_if = "Option::is_none")]
        version: Option<VersionOut<'a>>,
    }
    #[derive(Serialize)]
    struct Out<'a> {
        results: Vec<Found<'a>>,
        missing: Vec<&'a str>,
    }
    let mut out = Out { results: Vec::new(), missing: Vec::new() };
    for id in &body.ids {
        let r = PackageRef::parse(id)
            .ok_or_else(|| ApiError::bad_request(format!("{id:?} is not Owner-Name or Owner-Name-1.2.3")))?;
        let Some(p) = community.package(&r.owner, &r.name) else {
            out.missing.push(id);
            continue;
        };
        let version = match &r.version {
            None => None,
            Some((_, v)) => match p.version(v) {
                Some(v) => Some(version_out(&state.urls, &community.id, p, v)),
                None => {
                    out.missing.push(id);
                    continue;
                }
            },
        };
        let package = package_out(&state.urls, &community.id, p, like_count(&likes, p), body.history);
        out.results.push(Found { id, package, version });
    }
    Ok(Json(out).into_response())
}

type VersionPath = Path<(String, String, String, String)>;

async fn version_detail(
    State(state): State<Arc<AppState>>,
    Path((c, owner, name, version)): VersionPath,
) -> Result<Response, ApiError> {
    let index = state.index();
    let community = find_community(&index, &c)?;
    let p = find_package(community, &owner, &name)?;
    let v = find_version(p, &version)?;
    Ok(Json(version_out(&state.urls, &community.id, p, v)).into_response())
}

const MARKDOWN: &str = "text/markdown; charset=utf-8";

async fn readme(
    State(state): State<Arc<AppState>>,
    Path((c, owner, name, version)): VersionPath,
) -> Result<Response, ApiError> {
    let index = state.index();
    let v = find_version(find_package(find_community(&index, &c)?, &owner, &name)?, &version)?;
    Ok(([(header::CONTENT_TYPE, MARKDOWN)], v.file.contents.readme.clone()).into_response())
}

async fn changelog(
    State(state): State<Arc<AppState>>,
    Path((c, owner, name, version)): VersionPath,
) -> Result<Response, ApiError> {
    let index = state.index();
    let v = find_version(find_package(find_community(&index, &c)?, &owner, &name)?, &version)?;
    match &v.file.contents.changelog {
        Some(text) => Ok(([(header::CONTENT_TYPE, MARKDOWN)], text.clone()).into_response()),
        None => Err(ApiError::not_found(format!("{} has no CHANGELOG.md", v.full_name))),
    }
}

async fn icon(
    State(state): State<Arc<AppState>>,
    Path((c, owner, name, version)): VersionPath,
) -> Result<Response, ApiError> {
    let index = state.index();
    let v = find_version(find_package(find_community(&index, &c)?, &owner, &name)?, &version)?;
    let headers = [(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "public, max-age=86400")];
    Ok((headers, v.file.contents.icon.clone()).into_response())
}

async fn download(
    State(state): State<Arc<AppState>>,
    Path((c, owner, name, version)): VersionPath,
    request: Request,
) -> Result<Response, ApiError> {
    let (path, full_name) = {
        let index = state.index();
        let v = find_version(find_package(find_community(&index, &c)?, &owner, &name)?, &version)?;
        (v.file.path.clone(), v.full_name.clone())
    };
    let counts = request.method() == Method::GET && starts_at_zero(request.headers());
    let response = match ServeFile::new(&path).oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let mut response = response.map(axum::body::Body::new);
    if response.status().is_success() {
        if counts {
            state.count_download(&c, &full_name);
        }
        let disposition = format!("attachment; filename=\"{full_name}.zip\"");
        response.headers_mut().insert(header::CONTENT_DISPOSITION, disposition.parse().expect("ASCII file name"));
    }
    Ok(response)
}

/// Resumed downloads (a Range that does not start at byte 0) are not counted again.
fn starts_at_zero(headers: &HeaderMap) -> bool {
    match headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        None => true,
        Some(range) => range.trim().starts_with("bytes=0-"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use axum::body::Body;
    use serde_json::{Value, json};

    async fn server() -> TestServer {
        let with_extras = manifest_with(
            "Mod",
            "2.0.0",
            json!({"incompatibilities": ["Rival-Thing", "Old-Lib-1.0.0"], "load_priority": 7}),
        );
        TestServer::new(
            |c| {
                c.communities.push(crate::config::CommunityConfig {
                    identifier: "valheim".into(),
                    name: Some("Valheim".into()),
                    categories: vec!["Tools".into()],
                    ..Default::default()
                })
            },
            &[
                ("valheim/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[])),
                (
                    "valheim/Team-Mod-2.0.0.zip",
                    package_zip_with(&with_extras, &[("CHANGELOG.md", b"## 2.0.0\nNew things.")]),
                ),
                ("valheim/Team-Lib-1.0.0.zip", package_zip("Lib", "1.0.0", &[])),
                ("valheim/packages.yaml", b"Team-Mod:\n  categories: [Tools, Hildir's Request Update]\n".to_vec()),
            ],
        )
        .await
    }

    #[tokio::test]
    async fn communities_and_categories() {
        let s = server().await;
        let all = s.get("/api/v2/communities").await.json();
        let valheim = &all["communities"][0];
        assert_eq!(valheim["identifier"], "valheim");
        assert_eq!(valheim["name"], "Valheim");
        assert_eq!(valheim["package_count"], 2);
        assert_eq!(valheim["listing_url"], "http://modhost.test/c/valheim/api/v1/package-listing-index/");
        assert_eq!(
            valheim["categories"],
            json!([
                {"name": "Tools", "slug": "tools", "package_count": 1},
                {"name": "Hildir's Request Update", "slug": "hildirs-request-update", "package_count": 1}
            ])
        );
        assert_eq!(s.get("/api/v2/communities/valheim").await.json()["identifier"], "valheim");
        let missing = s.get("/api/v2/communities/nope").await;
        assert_eq!(missing.status, StatusCode::NOT_FOUND);
        assert!(missing.json()["error"].as_str().unwrap().contains("no community"));
        assert_eq!(s.get("/api/v2/nothing").await.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn communities_describe_their_modpacks() {
        use crate::config::CommunityConfig;
        use crate::modpacks::Kind;
        let configured = |id: &str| CommunityConfig { identifier: id.into(), ..Default::default() };
        let s = TestServer::new(
            |c| {
                c.communities = vec![
                    configured("conan-exiles"),
                    configured("rimworld"),
                    configured("minecraft"),
                    configured("skyrim"),
                    configured("skyrim-special-edition"),
                    configured("grounded-2"),
                    CommunityConfig {
                        mod_kinds: Some(vec![Kind::Workshop]),
                        config_dirs: Some(vec!["Saved/Config/".into()]),
                        strata_modpacks: Some(true),
                        nexus_domain: Some("mygame".into()),
                        ..configured("my-game")
                    },
                ]
            },
            &[
                ("valheim/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[])),
                ("lethal-company/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[])),
                ("v-rising/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[])),
                ("hades-ii/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[])),
            ],
        )
        .await;
        let shared: Value = serde_json::from_str(include_str!("../tests/fixtures/modpack-definitions.json")).unwrap();
        for (id, rules) in shared["communities"].as_object().unwrap() {
            let c = s.get(&format!("/api/v2/communities/{id}")).await.json();
            assert_eq!(&c["modpacks"], rules, "{id} matches the shared case file");
        }
        let server = &s;
        let c = |id: &str| {
            let uri = format!("/api/v2/communities/{id}");
            async move { server.get(&uri).await }
        };
        let fields = |v: Value| {
            (
                v["name"].clone(),
                v["packages"].clone(),
                v["strata_modpacks"].clone(),
                v["nexus_domain"].clone(),
                v["steam_app_id"].clone(),
            )
        };
        assert_eq!(
            fields(c("valheim").await.json()),
            (json!("Valheim"), json!(true), json!(true), json!("valheim"), json!(892970))
        );
        assert_eq!(
            fields(c("conan-exiles").await.json()),
            (json!("Conan Exiles"), json!(false), json!(true), json!("conanexiles"), json!(440900))
        );
        assert_eq!(
            fields(c("minecraft").await.json()),
            (json!("Minecraft"), json!(false), json!(true), Value::Null, Value::Null)
        );
        assert_eq!(
            fields(c("lethal-company").await.json()),
            (json!("Lethal Company"), json!(true), json!(false), Value::Null, json!(1966720))
        );
        assert_eq!(
            fields(c("v-rising").await.json()),
            (json!("V Rising"), json!(true), json!(true), json!("vrising"), json!(1604030))
        );
        assert_eq!(
            fields(c("hades-ii").await.json()),
            (json!("Hades II"), json!(true), json!(true), Value::Null, json!(1145350))
        );
        assert_eq!(
            fields(c("skyrim-special-edition").await.json()),
            (json!("Skyrim Special Edition"), json!(false), json!(true), json!("skyrimspecialedition"), json!(489830))
        );
        let mine = c("my-game").await.json();
        assert_eq!(
            mine["modpacks"],
            json!({"formats": [2], "mod_kinds": ["workshop"], "config_dirs": ["Saved/Config/"], "max_readme": 100000, "max_icon": 524288})
        );
        assert_eq!(mine["nexus_domain"], "mygame");
    }

    #[tokio::test]
    async fn package_with_and_without_history() {
        let s = server().await;
        let p = s.get("/api/v2/communities/valheim/packages/Team/Mod").await.json();
        assert_eq!(p["full_name"], "Team-Mod");
        assert_eq!(p["categories"][1]["slug"], "hildirs-request-update");
        assert!(p.get("versions").is_none());
        let latest = &p["latest"];
        assert_eq!(latest["version_number"], "2.0.0");
        assert_eq!(latest["incompatibilities"], json!(["Rival-Thing", "Old-Lib-1.0.0"]));
        assert_eq!(latest["load_priority"], 7);
        assert_eq!(
            latest["changelog_url"],
            "http://modhost.test/api/v2/communities/valheim/packages/Team/Mod/2.0.0/changelog"
        );
        assert!(latest["date_created"].as_str().unwrap().ends_with('Z'));

        let h = s.get("/api/v2/communities/valheim/packages/Team/Mod?history=true").await.json();
        let versions: Vec<&str> =
            h["versions"].as_array().unwrap().iter().map(|v| v["version_number"].as_str().unwrap()).collect();
        assert_eq!(versions, ["2.0.0", "1.0.0"]);
        assert_eq!(h["versions"][1]["load_priority"], Value::Null);
        assert_eq!(h["versions"][1]["changelog_url"], Value::Null);

        assert_eq!(s.get("/api/v2/communities/valheim/packages/Team/Nope").await.status, StatusCode::NOT_FOUND);
        assert_eq!(
            s.get("/api/v2/communities/valheim/packages/Team/Mod?history=maybe").await.status,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn exact_version_readme_changelog_icon() {
        let s = server().await;
        let v = s.get("/api/v2/communities/valheim/packages/Team/Mod/1.0.0").await.json();
        assert_eq!((v["namespace"].as_str(), v["full_name"].as_str()), (Some("Team"), Some("Team-Mod-1.0.0")));
        assert_eq!(s.get("/api/v2/communities/valheim/packages/Team/Mod/9.9.9").await.status, StatusCode::NOT_FOUND);

        let readme = s.get("/api/v2/communities/valheim/packages/Team/Mod/2.0.0/readme").await;
        assert_eq!(readme.headers[header::CONTENT_TYPE], MARKDOWN);
        assert_eq!(readme.text(), "# Mod");
        let changelog = s.get("/api/v2/communities/valheim/packages/Team/Mod/2.0.0/changelog").await;
        assert_eq!(changelog.text(), "## 2.0.0\nNew things.");
        let none = s.get("/api/v2/communities/valheim/packages/Team/Mod/1.0.0/changelog").await;
        assert_eq!(none.status, StatusCode::NOT_FOUND);

        let icon = s.get("/api/v2/communities/valheim/packages/Team/Mod/1.0.0/icon").await;
        assert_eq!(icon.headers[header::CONTENT_TYPE], "image/png");
        assert_eq!(crate::package::png_size(&icon.body), Some((256, 256)));
    }

    #[tokio::test]
    async fn list_filters_sorts_pages() {
        let s = server().await;
        let names = |v: &Value| -> Vec<String> {
            v["packages"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap().to_string()).collect()
        };
        let all = s.get("/api/v2/communities/valheim/packages?sort=name").await.json();
        assert_eq!((all["total"].as_u64(), names(&all)), (Some(2), vec!["Lib".to_string(), "Mod".into()]));
        assert!(all["packages"][0].get("versions").is_none());
        let tools = s.get("/api/v2/communities/valheim/packages?category=tools&history=true").await.json();
        assert_eq!(names(&tools), ["Mod"]);
        assert_eq!(tools["packages"][0]["versions"].as_array().unwrap().len(), 2);
        let q = s.get("/api/v2/communities/valheim/packages?q=lib").await.json();
        assert_eq!(names(&q), ["Lib"]);
        let paged = s.get("/api/v2/communities/valheim/packages?sort=name&page=2&per_page=1").await.json();
        assert_eq!(
            (paged["total"].as_u64(), paged["page"].as_u64(), names(&paged)),
            (Some(2), Some(2), vec!["Mod".into()])
        );
        for sort in ["updated", "created", "downloads"] {
            let r = s.get(&format!("/api/v2/communities/valheim/packages?sort={sort}")).await;
            assert_eq!(r.status, StatusCode::OK, "{sort}");
        }
        for bad in ["sort=best", "per_page=0", "per_page=501", "page=0"] {
            let r = s.get(&format!("/api/v2/communities/valheim/packages?{bad}")).await;
            assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
            assert!(r.json()["error"].is_string());
        }
    }

    #[tokio::test]
    async fn lookup_resolves_many_ids() {
        let s = server().await;
        let lookup = |body: Value| {
            let req = Request::post("/api/v2/communities/valheim/packages/lookup")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            s.send(req)
        };
        let res = lookup(json!({"ids": ["Team-Mod", "Team-Lib-1.0.0", "Team-Mod-9.0.0", "Other-Thing"]})).await;
        assert_eq!(res.status, StatusCode::OK);
        let v = res.json();
        assert_eq!(v["missing"], json!(["Team-Mod-9.0.0", "Other-Thing"]));
        assert_eq!(v["results"][0]["id"], "Team-Mod");
        assert_eq!(v["results"][0]["package"]["latest"]["version_number"], "2.0.0");
        assert!(v["results"][0].get("version").is_none());
        assert_eq!(v["results"][1]["version"]["full_name"], "Team-Lib-1.0.0");

        let with_history = lookup(json!({"ids": ["Team-Mod"], "history": true})).await.json();
        assert_eq!(with_history["results"][0]["package"]["versions"].as_array().unwrap().len(), 2);
        assert_eq!(lookup(json!({"ids": ["not valid"]})).await.status, StatusCode::BAD_REQUEST);
        assert_eq!(lookup(json!({"names": []})).await.status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn download_serves_the_zip_and_counts() {
        let s = server().await;
        let path = "/api/v2/communities/valheim/packages/Team/Lib/1.0.0/download";
        let res = s.get(path).await;
        assert_eq!(res.status, StatusCode::OK);
        assert_eq!(res.headers[header::CONTENT_TYPE], "application/zip");
        assert_eq!(res.headers[header::CONTENT_DISPOSITION], "attachment; filename=\"Team-Lib-1.0.0.zip\"");
        assert_eq!(res.body.as_ref(), std::fs::read(s.packages().join("valheim/Team-Lib-1.0.0.zip")).unwrap());

        let resumed = s.get_with(path, &[("range", "bytes=10-")]).await;
        assert_eq!(resumed.status, StatusCode::PARTIAL_CONTENT);
        let head = s.send(Request::head(path).body(Body::empty()).unwrap()).await;
        assert_eq!(head.status, StatusCode::OK);

        s.state.save_downloads();
        s.rescan().await;
        let lib = s.get("/api/v2/communities/valheim/packages/Team/Lib").await.json();
        assert_eq!(lib["latest"]["downloads"], 1, "only the full GET counts");
        assert_eq!(lib["total_downloads"], 1);
        let saved: Value = serde_json::from_slice(&std::fs::read(s.data().join("downloads.json")).unwrap()).unwrap();
        assert_eq!(saved["valheim/Team-Lib-1.0.0"], 1);
    }
}
