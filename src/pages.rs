//! Server-rendered HTML for people: communities, a searchable package list and package pages.

use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use maud::{DOCTYPE, Markup, PreEscaped, html};
use pulldown_cmark::{Options, Parser};
use serde::Deserialize;

use crate::auth::{MaybeViewer, Viewer, csrf_field};
use crate::index::{Community, Package, Search, Sort, sha256_hex};
use crate::manifest::PackageRef;
use crate::server::AppState;
use crate::{modpack_pages, strata};

const PAGE_SIZE: usize = 50;
const STYLE: &str = include_str!("../static/style.css");
/// Part of the stylesheet URL, so browsers fetch the new one after an upgrade despite caching it.
static STYLE_VERSION: LazyLock<String> = LazyLock::new(|| sha256_hex(STYLE.as_bytes())[..12].to_string());

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/", get(home))
        .route("/c/{c}/", get(community_page))
        .route("/c/{c}/p/{owner}/{name}/", get(package_page))
        .route("/static/style.css", get(stylesheet))
}

async fn stylesheet() -> Response {
    let headers =
        [(header::CONTENT_TYPE, "text/css; charset=utf-8"), (header::CACHE_CONTROL, "public, max-age=604800")];
    (headers, STYLE).into_response()
}

fn layout(state: &AppState, viewer: Option<&Viewer>, title: &str, body: Markup) -> Html<String> {
    let path = |p: &str| state.urls.path(p);
    Html(
        html! {
            (DOCTYPE)
            html lang="en" {
                head {
                    meta charset="utf-8";
                    meta name="viewport" content="width=device-width, initial-scale=1";
                    title { (title) " · " (state.config.site_name) }
                    link rel="stylesheet" href={ (state.urls.stylesheet()) "?v=" (*STYLE_VERSION) };
                }
                body {
                    header.site {
                        a.brand href=(state.urls.home()) { (state.config.site_name) }
                        nav.user {
                            @if let Some(v) = viewer {
                                @if v.active() { a href=(path("/upload/")) { "Upload" } }
                                @if v.is_admin { a href=(path("/admin/")) { "Admin" } }
                                a href=(path("/account/")) { (v.user.username) }
                                form.inline method="post" action=(path("/signout")) {
                                    (csrf_field(v))
                                    button.link type="submit" { "Sign out" }
                                }
                            } @else if state.config.sign_in_enabled() {
                                a href=(path("/signin/")) { "Sign in" }
                            }
                        }
                    }
                    main { (body) }
                    @if !state.config.docs_url.is_empty() {
                        footer.site { (docs_link(state, "", "API documentation")) }
                    }
                }
            }
        }
        .into_string(),
    )
}

/// A link into the API docs, or nothing when the config turns them off.
pub fn docs_link(state: &AppState, section: &str, text: &str) -> Markup {
    let docs = &state.config.docs_url;
    html! { @if !docs.is_empty() { a href={ (docs) (section) } { (text) } } }
}

/// A page that can differ per signed-in person, so shared caches must not keep it.
pub fn page(state: &AppState, viewer: Option<&Viewer>, title: &str, body: Markup) -> Response {
    ([(header::CACHE_CONTROL, "private, no-cache")], layout(state, viewer, title, body)).into_response()
}

/// A page with account details, tokens or forms; nothing may keep a copy.
pub fn private_page(state: &AppState, viewer: Option<&Viewer>, title: &str, body: Markup) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], layout(state, viewer, title, body)).into_response()
}

pub fn message(state: &AppState, viewer: Option<&Viewer>, status: StatusCode, title: &str, text: &str) -> Response {
    let body = html! { h1 { (title) } p { (text) } };
    let mut res = private_page(state, viewer, title, body);
    *res.status_mut() = status;
    res
}

pub fn not_found(state: &AppState, viewer: Option<&Viewer>, text: &str) -> Response {
    message(state, viewer, StatusCode::NOT_FOUND, "Not found", text)
}

/// A short status line from a `?n=` code; codes map to fixed texts, so nothing from the URL is shown.
pub fn notice(text: Option<(&str, bool)>) -> Markup {
    html! {
        @if let Some((text, error)) = text {
            @if error { p.error { (text) } } @else { p.notice { (text) } }
        }
    }
}

/// README and CHANGELOG markdown comes from uploaded packages, so the HTML is sanitized.
pub fn render_markdown(markdown: &str) -> String {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, Parser::new_ext(markdown, options));
    ammonia::clean(&html)
}

async fn home(State(state): State<Arc<AppState>>, MaybeViewer(viewer): MaybeViewer) -> Response {
    let index = state.index();
    let strata_community = index.communities.iter().map(|c| c.id.as_str()).find(|c| strata::supports(c));
    let body = html! {
        (strata::buttons(&state, strata_community))
        h1 { "Communities" }
        @if index.communities.is_empty() {
            p.muted { "No communities yet. Add a folder per community (for example " code { "valheim" } ") to the server's packages folder and put package zips in it." }
        }
        ul.cards {
            @for c in &index.communities {
                li.card {
                    h2 { a href=(state.urls.community_page(&c.id)) { (c.name) } }
                    p.muted {
                        (c.packages.len()) " packages"
                        @let modpacks = state.db.modpack_count(&c.id).unwrap_or(0);
                        @if modpacks > 0 { " · " a href=(state.urls.modpacks_page(&c.id)) { (modpacks) " modpacks" } }
                        @if !c.problems.is_empty() { " · " (c.problems.len()) " files skipped" }
                    }
                    (source_urls(&state, c))
                }
            }
        }
    };
    page(&state, viewer.as_ref(), "Communities", body)
}

fn source_urls(state: &AppState, c: &Community) -> Markup {
    html! {
        dl.source {
            dt { "Listing URL" } dd { code { (state.urls.listing_index(&c.id)) } }
            dt { "Plain listing" } dd { code { (state.urls.v1_packages(&c.id)) } }
            dt { "API" } dd { code { (state.urls.community_api(&c.id)) } " " (docs_link(state, "#api-v2", "docs")) }
        }
    }
}

#[derive(Deserialize)]
struct PageQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    category: String,
    sort: Option<String>,
    page: Option<String>,
}

async fn community_page(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path(c): Path<String>,
    Query(query): Query<PageQuery>,
) -> Response {
    let index = state.index();
    let Some(community) = index.community(&c) else {
        return not_found(&state, viewer.as_ref(), &format!("There is no community {c}."));
    };
    let sort = query.sort.as_deref().and_then(Sort::parse).unwrap_or_default();
    let page = query.page.as_deref().and_then(|p| p.parse().ok()).filter(|&p| p >= 1).unwrap_or(1);
    let category = Some(query.category.as_str()).filter(|s| !s.is_empty());
    let (total, hits) = community.search(&Search { q: &query.q, category, sort, page, per_page: PAGE_SIZE });
    let pages = total.div_ceil(PAGE_SIZE).max(1);
    let page_link = |p: usize| {
        let params =
            [("q", query.q.as_str()), ("category", &query.category), ("sort", sort.as_str()), ("page", &p.to_string())];
        let params: Vec<_> = params.into_iter().filter(|(_, v)| !v.is_empty()).collect();
        format!("{}?{}", state.urls.community_page(&c), serde_urlencoded::to_string(params).unwrap_or_default())
    };

    let body = html! {
        (strata::buttons(&state, Some(&community.id)))
        h1 { (community.name) }
        (modpack_pages::tabs(&state, community, modpack_pages::Tab::Packages))
        @if viewer.as_ref().is_some_and(Viewer::active) {
            p { a.button href=(state.urls.path(&format!("/c/{c}/upload/"))) { "Upload a package" } }
        }
        (source_urls(&state, community))
        form.search method="get" action=(state.urls.community_page(&c)) {
            input type="search" name="q" value=(query.q) placeholder="Search packages" aria-label="Search packages";
            select name="category" aria-label="Category" {
                option value="" { "All categories" }
                @for cat in &community.categories {
                    option value=(cat.slug) selected[cat.slug == query.category] { (cat.name) " (" (cat.package_count) ")" }
                }
            }
            select name="sort" aria-label="Sort" {
                @for s in Sort::ALL {
                    option value=(s.as_str()) selected[s == sort] { (sort_label(s)) }
                }
            }
            button type="submit" { "Search" }
        }
        p.muted { (total) " packages" }
        ul.packages {
            @for p in &hits { (package_row(&state, community, p)) }
        }
        @if pages > 1 {
            nav.pager {
                @if page > 1 { a href=(page_link(page - 1)) { "← Previous" } }
                span.muted { "Page " (page) " of " (pages) }
                @if page < pages { a href=(page_link(page + 1)) { "Next →" } }
            }
        }
        @if !community.problems.is_empty() {
            section.problems {
                h2 { "Skipped files" }
                p.muted { "These files are not listed. Fix them and they are picked up on the next scan." }
                table {
                    thead { tr { th { "File" } th { "Problem" } } }
                    tbody {
                        @for problem in &community.problems {
                            tr { td { code { (problem.file) } } td { (problem.error) } }
                        }
                    }
                }
            }
        }
    };
    self::page(&state, viewer.as_ref(), &community.name, body)
}

fn sort_label(sort: Sort) -> &'static str {
    match sort {
        Sort::Updated => "Recently updated",
        Sort::Created => "Newest",
        Sort::Name => "Name",
        Sort::Downloads => "Most downloaded",
    }
}

fn package_row(state: &AppState, c: &Community, p: &Package) -> Markup {
    let latest = p.latest();
    let m = latest.file.manifest();
    html! {
        li.package {
            img.icon src=(state.urls.icon(&c.id, &p.owner, &p.name, &m.version_number)) alt="" width="64" height="64" loading="lazy";
            div {
                h3 {
                    a href=(state.urls.package_page(&c.id, &p.owner, &p.name)) { (p.name) }
                    " " span.muted { "by " (p.owner) }
                }
                p { (m.description) }
                p.meta {
                    "v" (m.version_number) " · " (p.total_downloads)
                    @if p.total_downloads == 1 { " download" } @else { " downloads" }
                    " · updated " (p.date_updated.format("%Y-%m-%d"))
                    @for cat in &p.categories { " " span.tag { (cat) } }
                    @if p.deprecated { " " span.tag.warn { "Deprecated" } }
                    @if p.nsfw { " " span.tag.warn { "NSFW" } }
                }
            }
        }
    }
}

async fn package_page(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path((c, owner, name)): Path<(String, String, String)>,
) -> Response {
    let index = state.index();
    let Some(community) = index.community(&c) else {
        return not_found(&state, viewer.as_ref(), &format!("There is no community {c}."));
    };
    let Some(p) = community.package(&owner, &name) else {
        return not_found(&state, viewer.as_ref(), &format!("{} has no package {owner}-{name}.", community.name));
    };
    let latest = p.latest();
    let m = latest.file.manifest();
    let download = |v: &str| state.urls.download(&c, &p.owner, &p.name, v);
    let manage = |action: &str| state.urls.path(&format!("/c/{c}/p/{}/{}/{action}", p.owner, p.name));
    let can_deprecate = viewer.as_ref().is_some_and(|v| v.is_admin || v.member_of(&p.owner));
    let admin = viewer.as_ref().filter(|v| v.is_admin);

    let body = html! {
        p.crumbs { a href=(state.urls.community_page(&c)) { (community.name) } }
        div.package-head {
            img.icon src=(state.urls.icon(&c, &p.owner, &p.name, &m.version_number)) alt="" width="128" height="128";
            div {
                h1 { (p.name) " " span.muted { "by " (p.owner) } }
                p { (m.description) }
                p.actions {
                    a.button href=(download(&m.version_number)) { "Download " (m.version_number) }
                    @if !m.website_url.is_empty() { a href=(m.website_url) rel="nofollow noopener" { "Website" } }
                    @if let Some(link) = &p.donation_link { a href=(link) rel="nofollow noopener" { "Donate" } }
                }
                p {
                    @for cat in &p.categories { span.tag { (cat) } " " }
                    @if p.deprecated { span.tag.warn { "Deprecated" } }
                    @if p.nsfw { span.tag.warn { "NSFW" } }
                }
                @if let Some(v) = viewer.as_ref().filter(|_| can_deprecate) {
                    form.inline method="post" action=(manage("deprecate")) {
                        (csrf_field(v))
                        input type="hidden" name="deprecated" value=(if p.deprecated { "false" } else { "true" });
                        button.secondary type="submit" { @if p.deprecated { "Undeprecate" } @else { "Deprecate" } }
                    }
                }
            }
        }
        dl.facts {
            dt { "Install id" } dd { code { (latest.full_name) } }
            dt { "Downloads" } dd { (p.total_downloads) }
            dt { "Dependencies" }
            dd { (ref_list(&state, community, &m.dependencies)) }
            @if !m.incompatibilities.is_empty() {
                dt { "Incompatible with" }
                dd { (ref_list(&state, community, &m.incompatibilities)) }
            }
            @if let Some(priority) = m.load_priority {
                dt { "Load priority" } dd { (priority) }
            }
        }
        section.markdown { (PreEscaped(render_markdown(&latest.file.contents.readme))) }
        @if let Some(changelog) = &latest.file.contents.changelog {
            details.changelog {
                summary { "Changelog" }
                div.markdown { (PreEscaped(render_markdown(changelog))) }
            }
        }
        section {
            h2 { "Versions" }
            table.versions {
                thead {
                    tr {
                        th { "Version" } th { "Released" } th { "Downloads" } th { "Size" } th {}
                        @if admin.is_some() { th {} }
                    }
                }
                tbody {
                    @for v in &p.versions {
                        @let vn = &v.file.manifest().version_number;
                        tr {
                            td { (vn) }
                            td { (v.date_created.format("%Y-%m-%d")) }
                            td { (v.downloads) }
                            td { (human_size(v.file.file_size)) }
                            td { a href=(download(vn)) { "Download" } }
                            @if let Some(admin) = admin {
                                td {
                                    details.remove {
                                        summary { "Remove" }
                                        form method="post" action=(manage(&format!("{vn}/remove"))) {
                                            (csrf_field(admin))
                                            button.danger type="submit" { "Remove " (vn) " from the server" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    };
    page(&state, viewer.as_ref(), &p.full_name, body)
}

/// Dependency or incompatibility strings, linked when this community has the package.
fn ref_list(state: &AppState, c: &Community, refs: &[String]) -> Markup {
    html! {
        @if refs.is_empty() {
            span.muted { "None" }
        } @else {
            ul.refs {
                @for s in refs {
                    @let found = PackageRef::parse(s).and_then(|r| c.package(&r.owner, &r.name));
                    li {
                        @match found {
                            Some(p) => { a href=(state.urls.package_page(&c.id, &p.owner, &p.name)) { (s) } }
                            None => { (s) " " span.muted { "(not on this server)" } }
                        }
                    }
                }
            }
        }
    }
}

pub fn human_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1 << 20) as f64),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} B"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    #[test]
    fn markdown_is_sanitized() {
        let html =
            render_markdown("# Hi\n<script>alert(1)</script>\n[x](javascript:alert(2)) <img src=x onerror=alert(3)>");
        assert!(html.contains("<h1>Hi</h1>"));
        assert!(!html.contains("<script") && !html.contains("javascript:") && !html.contains("onerror"), "{html}");
    }

    #[tokio::test]
    async fn pages_render() {
        let readme = "# Mod\n<script>alert(1)</script>";
        let zip = package_zip_with(
            &manifest("Mod", "1.0.0", &["Team-Lib-1.0.0", "Else-Where-2.0.0"]),
            &[("README.md", readme.as_bytes())],
        );
        let s = TestServer::new(
            |_| {},
            &[
                ("valheim/Team-Mod-1.0.0.zip", zip),
                ("valheim/Team-Lib-1.0.0.zip", package_zip("Lib", "1.0.0", &[])),
                ("valheim/broken.zip", b"nope".to_vec()),
            ],
        )
        .await;

        let home = s.get("/").await;
        assert_eq!(home.status, StatusCode::OK);
        assert!(home.text().contains("http://modhost.test/c/valheim/api/v1/package-listing-index/"));
        let docs = crate::config::DOCS_URL;
        assert!(home.text().contains(&format!("<a href=\"{docs}\">API documentation</a>")));
        assert!(home.text().contains(&format!("<a href=\"{docs}#api-v2\">docs</a>")));

        let list = s.get("/c/valheim/?q=lib").await.text();
        assert!(list.contains(">Lib</a>") && !list.contains(">Mod</a>"));
        assert!(list.contains("Skipped files") && list.contains("broken.zip"));

        let page = s.get("/c/valheim/p/Team/Mod/").await.text();
        assert!(page.contains("<h1>Mod</h1>"));
        assert!(!page.contains("<script>alert"));
        assert!(page.contains("href=\"http://modhost.test/c/valheim/p/Team/Lib/\""));
        assert!(page.contains("Else-Where-2.0.0 <span class=\"muted\">(not on this server)</span>"));

        assert_eq!(s.get("/c/valheim/p/Team/Nope/").await.status, StatusCode::NOT_FOUND);
        assert_eq!(s.get("/static/style.css").await.headers[header::CONTENT_TYPE], "text/css; charset=utf-8");
    }

    #[tokio::test]
    async fn docs_links_follow_the_config() {
        let elsewhere = TestServer::new(|c| c.docs_url = "https://docs.example.com/api".into(), &[]).await;
        assert!(
            elsewhere.get("/").await.text().contains("<a href=\"https://docs.example.com/api\">API documentation</a>")
        );
        let off = TestServer::new(
            |c| c.docs_url = String::new(),
            &[("valheim/Team-Lib-1.0.0.zip", package_zip("Lib", "1.0.0", &[]))],
        )
        .await;
        let home = off.get("/").await.text();
        assert!(!home.contains("API documentation") && !home.contains(">docs</a>") && !home.contains("<footer"));
    }

    #[tokio::test]
    async fn slashless_paths_redirect_safely() {
        let s = TestServer::new(|_| {}, &[]).await;
        let res = s.get("/c/valheim?q=x").await;
        assert_eq!(res.status, StatusCode::PERMANENT_REDIRECT);
        assert_eq!(res.headers[header::LOCATION], "/c/valheim/?q=x");
        assert_eq!(s.get("//evil.example").await.status, StatusCode::NOT_FOUND);
        assert_eq!(s.get("/api/v2/communities/x/nothing").await.status, StatusCode::NOT_FOUND);
    }
}
