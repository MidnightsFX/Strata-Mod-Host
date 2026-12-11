//! Server-rendered HTML for people: communities, a searchable package list and package pages.

use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use chrono::{DateTime, Utc};
use maud::{DOCTYPE, Markup, PreEscaped, html};
use pulldown_cmark::{Options, Parser};
use serde::Deserialize;
use tracing::error;

use crate::auth::{MaybeViewer, Viewer, csrf_field};
use crate::index::{Community, Package, Search, Sort, sha256_hex};
use crate::manifest::PackageRef;
use crate::server::AppState;
use crate::{art, modpack_pages, strata};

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
                        a.brand href=(state.urls.home()) {
                            span.brand-mark { (icon(Icon::Package)) }
                            span.brand-name { (state.config.site_name) }
                        }
                        nav.user {
                            (docs_link(state, "", "API documentation"))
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

/// READMEs and changelogs are written by uploaders, so the HTML is sanitized.
pub fn render_markdown(markdown: &str) -> String {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, Parser::new_ext(markdown, options));
    ammonia::clean(&html)
}

#[derive(Clone, Copy)]
pub enum Icon {
    Package,
    Download,
    Modpack,
    Clock,
    Version,
    Size,
    Calendar,
    Globe,
    Heart,
    Like,
}

pub fn icon(icon: Icon) -> Markup {
    let paths = match icon {
        Icon::Package => "M3 7.5 12 3l9 4.5v9L12 21l-9-4.5zM3 7.5 12 12l9-4.5M12 12v9",
        Icon::Download => "M12 4v11m-5-5 5 5 5-5M5 20h14",
        Icon::Modpack => "M12 3 21 8l-9 5-9-5zm-9 9.5 9 5 9-5",
        Icon::Clock => "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zm0 4v5l3 2",
        Icon::Version => "M4 4h7l9 9-7 7-9-9zm4.5 3a1.5 1.5 0 1 0 0 3 1.5 1.5 0 0 0 0-3z",
        Icon::Size => "M6 3h9l4 4v14H6zm9 0v4h4",
        Icon::Calendar => "M4 6h16v14H4zm0 4h16M8 3v4m8-4v4",
        Icon::Globe => "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM3 12h18M12 3c3 3 3 15 0 18M12 3c-3 3-3 15 0 18",
        Icon::Heart => "M12 20s-7.5-4.6-7.5-10.2A4.2 4.2 0 0 1 12 7.2a4.2 4.2 0 0 1 7.5 2.6C19.5 15.4 12 20 12 20z",
        Icon::Like => "M3 11h4v9H3zm4 0 4-7a2 2 0 0 1 2 2.5L12 10h6.5a2 2 0 0 1 2 2.4l-1.4 6a2 2 0 0 1-2 1.6H7",
    };
    PreEscaped(format!(
        r#"<svg class="i" viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="{paths}"/></svg>"#
    ))
}

/// An icon and a number, with the label as the tooltip and for screen readers.
fn stat(i: Icon, value: impl std::fmt::Display, label: &str) -> Markup {
    html! { span.stat title=(label) { (icon(i)) (value) span.sr { " " (label) } } }
}

/// 950, 1.2K, 3.4M.
pub fn compact(n: u64) -> String {
    let short = |v: f64, suffix: &str| {
        let text = format!("{v:.1}");
        format!("{}{suffix}", text.strip_suffix(".0").unwrap_or(&text))
    };
    match n {
        n if n >= 1_000_000 => short(n as f64 / 1_000_000.0, "M"),
        n if n >= 1_000 => short(n as f64 / 1_000.0, "K"),
        n => n.to_string(),
    }
}

/// 1840 as 1,840.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

/// Package names use `_` for spaces.
fn display_name(name: &str) -> String {
    name.replace('_', " ")
}

fn day(t: DateTime<Utc>) -> String {
    t.format("%b %-d, %Y").to_string()
}

async fn home(State(state): State<Arc<AppState>>, MaybeViewer(viewer): MaybeViewer) -> Response {
    let index = state.index();
    let strata_community = index.communities.iter().find(|c| strata::adds_source(c));
    let body = html! {
        section.intro {
            h1.sr { (state.config.site_name) }
            (strata::buttons(&state, strata_community))
        }
        h2.section-head { "Communities" }
        @if index.communities.is_empty() {
            p.muted { "No communities yet. Add a folder per community (for example " code { "valheim" } ") to the server's packages folder and put package zips in it." }
        }
        (game_cards(&state, &index.communities, |c| state.urls.community_page(&c.id)))
    };
    page(&state, viewer.as_ref(), "Communities", body)
}

/// Each community as its game's cover art with a few numbers, linking to `href`.
pub fn game_cards<'a>(
    state: &AppState,
    communities: impl IntoIterator<Item = &'a Community>,
    href: impl Fn(&Community) -> String,
) -> Markup {
    html! {
        ul.games {
            @for c in communities {
                @let downloads: u64 = c.packages.iter().map(|p| p.total_downloads).sum();
                @let modpacks = state.db.modpack_count(&c.id).unwrap_or(0);
                li.game {
                    div.cover {
                        @match art::url(state, c.steam_app_id, art::Kind::Capsule) {
                            Some(src) => { img src=(src) alt="" loading="lazy"; }
                            None => { span.initial { (c.name.chars().next().unwrap_or('?').to_uppercase()) } }
                        }
                    }
                    h3 { a href=(href(c)) { (c.name) } }
                    p.stats {
                        @if c.serves_packages {
                            (stat(Icon::Package, compact(c.packages.len() as u64), "Packages"))
                            (stat(Icon::Download, compact(downloads), "Downloads"))
                        }
                        @if modpacks > 0 || !c.serves_packages { (stat(Icon::Modpack, compact(modpacks as u64), "Modpacks")) }
                    }
                }
            }
        }
    }
}

/// The top of a community's pages: its art, name, numbers, links and the Strata buttons.
pub fn community_hero(state: &AppState, c: &Community) -> Markup {
    let downloads: u64 = c.packages.iter().map(|p| p.total_downloads).sum();
    let modpacks = state.db.modpack_count(&c.id).unwrap_or(0);
    let hero_art = art::url(state, c.steam_app_id, art::Kind::Hero);
    html! {
        section.hero.has-art[hero_art.is_some()] {
            @if let Some(src) = &hero_art {
                img.hero-art src=(src) alt="";
            }
            div.hero-body {
                @if let Some(src) = art::url(state, c.steam_app_id, art::Kind::Capsule) {
                    img.hero-cover src=(src) alt="" width="96" height="144";
                }
                div {
                    h1 { (c.name) }
                    p.stats {
                        @if c.serves_packages {
                            (stat(Icon::Package, compact(c.packages.len() as u64), "Packages"))
                            (stat(Icon::Download, compact(downloads), "Downloads"))
                        }
                        @if modpacks > 0 || !c.serves_packages { (stat(Icon::Modpack, compact(modpacks as u64), "Modpacks")) }
                        @if let Some(url) = &c.discord_url { a href=(url) rel="nofollow noopener" { "Discord" } }
                        @if let Some(url) = &c.wiki_url { a href=(url) rel="nofollow noopener" { "Wiki" } }
                    }
                    (strata::buttons(state, Some(c)))
                }
            }
        }
    }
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
    if !community.serves_packages {
        return Redirect::to(&state.urls.modpacks_page(&c)).into_response();
    }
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
        (community_hero(&state, community))
        (modpack_pages::tabs(&state, community, modpack_pages::Tab::Packages))
        div.toolbar {
            form.search method="get" action=(state.urls.community_page(&c)) {
                input type="search" name="q" value=(query.q) placeholder="Search packages" aria-label="Search packages";
                select name="category" aria-label="Category" onchange="this.form.requestSubmit()" {
                    option value="" { "All categories" }
                    @for cat in &community.categories {
                        option value=(cat.slug) selected[cat.slug == query.category] { (cat.name) " (" (cat.package_count) ")" }
                    }
                }
                select name="sort" aria-label="Sort" onchange="this.form.requestSubmit()" {
                    @for s in Sort::ALL {
                        option value=(s.as_str()) selected[s == sort] { (sort_label(s)) }
                    }
                }
                button type="submit" { "Search" }
            }
            @if viewer.as_ref().is_some_and(Viewer::active) {
                a.button.secondary href=(state.urls.path(&format!("/c/{c}/upload/"))) { "Upload a package" }
            }
        }
        p.muted { (total) @if total == 1 { " package" } @else { " packages" } }
        ul.pkg-grid {
            @for p in &hits { (package_card(&state, community, p)) }
        }
        @if pages > 1 {
            nav.pager {
                @if page > 1 { a href=(page_link(page - 1)) { "← Previous" } }
                span.muted { "Page " (page) " of " (pages) }
                @if page < pages { a href=(page_link(page + 1)) { "Next →" } }
            }
        }
        details.panel.connect {
            summary { "Adding this community to a mod manager by hand" }
            (source_urls(&state, community))
        }
        @if !community.problems.is_empty() {
            section.panel.problems {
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

/// Categories a card shows before "+N more".
const CARD_TAGS: usize = 2;

fn package_card(state: &AppState, c: &Community, p: &Package) -> Markup {
    let latest = p.latest();
    let m = latest.file.manifest();
    let icon_url = state.urls.icon(&c.id, &p.owner, &p.name, &m.version_number);
    html! {
        li.pkg-card.off[p.deprecated] {
            div.pkg-art {
                img.backdrop src=(icon_url) alt="" loading="lazy";
                img src=(icon_url) alt="" width="96" height="96" loading="lazy";
            }
            div.pkg-body {
                h3 { a href=(state.urls.package_page(&c.id, &p.owner, &p.name)) { (display_name(&p.name)) } }
                p.by {
                    span { "by " (p.owner) }
                    span title="Last updated" { (icon(Icon::Clock)) (day(p.date_updated)) }
                }
                p.desc { (m.description) }
                p.chips {
                    @if p.pinned { span.tag.accent { "Pinned" } }
                    @if p.deprecated { span.tag.warn { "Deprecated" } }
                    @if p.nsfw { span.tag.warn { "NSFW" } }
                    @for cat in p.categories.iter().take(CARD_TAGS) { span.tag { (cat) } }
                    @if p.categories.len() > CARD_TAGS { span.muted { "+" (p.categories.len() - CARD_TAGS) " more" } }
                }
                p.stats {
                    (stat(Icon::Download, compact(p.total_downloads), "Downloads"))
                    (stat(Icon::Version, &m.version_number, "Version"))
                    (stat(Icon::Size, human_size(latest.file.file_size), "Size"))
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
    let can_deprecate = viewer.as_ref().filter(|v| v.is_admin || v.member_of(&p.owner));
    let admin = viewer.as_ref().filter(|v| v.is_admin);
    let category = p.categories.first().and_then(|name| community.categories.iter().find(|cat| &cat.name == name));
    let changelog = latest.file.contents.changelog.as_deref();

    let body = html! {
        nav.crumbs {
            a href=(state.urls.community_page(&c)) { (community.name) }
            @if let Some(cat) = category {
                " › " a href={ (state.urls.community_page(&c)) "?category=" (cat.slug) } { (cat.name) }
            }
            " › " span { (display_name(&p.name)) }
        }
        div.pkg-page {
            header.pkg-head {
                img src=(state.urls.icon(&c, &p.owner, &p.name, &m.version_number)) alt="" width="128" height="128";
                div {
                    h1 { (display_name(&p.name)) }
                    p.by { "by " (p.owner) }
                    p.desc { (m.description) }
                    p.chips {
                        @if p.deprecated { span.tag.warn { "Deprecated" } }
                        @if p.nsfw { span.tag.warn { "NSFW" } }
                        @for cat in &p.categories { span.tag { (cat) } }
                    }
                }
            }
            aside.pkg-side {
                a.button.big href=(download(&m.version_number)) { (icon(Icon::Download)) "Download " (m.version_number) }
                @if !m.website_url.is_empty() || p.donation_link.is_some() {
                    p.side-links {
                        @if !m.website_url.is_empty() { a href=(m.website_url) rel="nofollow noopener" { (icon(Icon::Globe)) "Website" } }
                        @if let Some(link) = &p.donation_link { a href=(link) rel="nofollow noopener" { (icon(Icon::Heart)) "Donate" } }
                    }
                }
                (like_row(&state, viewer.as_ref(), community, p))
                section.side-panel {
                    dl.facts {
                        dt { (icon(Icon::Download)) "Downloads" } dd { (thousands(p.total_downloads)) }
                        dt { (icon(Icon::Version)) "Version" } dd { (m.version_number) }
                        dt { (icon(Icon::Clock)) "Updated" } dd { (day(p.date_updated)) }
                        dt { (icon(Icon::Calendar)) "Released" } dd { (day(p.date_created)) }
                        dt { (icon(Icon::Size)) "Size" } dd { (human_size(latest.file.file_size)) }
                        @if let Some(priority) = m.load_priority {
                            dt { (icon(Icon::Modpack)) "Load priority" } dd { (priority) }
                        }
                    }
                    p.install-id { span.muted { "Install id" } code { (latest.full_name) } }
                }
                section.side-panel {
                    h2 { "Needs" }
                    (ref_list(&state, community, &m.dependencies))
                }
                @if !m.incompatibilities.is_empty() {
                    section.side-panel {
                        h2 { "Incompatible with" }
                        (ref_list(&state, community, &m.incompatibilities))
                    }
                }
                @if let Some(v) = can_deprecate {
                    section.side-panel {
                        h2 { "Manage" }
                        form.inline method="post" action=(manage("deprecate")) {
                            (csrf_field(v))
                            input type="hidden" name="deprecated" value=(if p.deprecated { "false" } else { "true" });
                            button.secondary type="submit" { @if p.deprecated { "Undeprecate" } @else { "Deprecate" } }
                        }
                    }
                }
            }
            div.pkg-main.tabset {
                input #tab-readme type="radio" name="tab" checked;
                label for="tab-readme" { "Readme" }
                @if changelog.is_some() {
                    input #tab-changelog type="radio" name="tab";
                    label for="tab-changelog" { "Changelog" }
                }
                input #tab-versions type="radio" name="tab";
                label for="tab-versions" { "Versions (" (p.versions.len()) ")" }
                section.tab-panel.readme.markdown { (PreEscaped(render_markdown(&latest.file.contents.readme))) }
                @if let Some(changelog) = changelog {
                    section.tab-panel.changelog.markdown { (PreEscaped(render_markdown(changelog))) }
                }
                section.tab-panel.versions {
                    table {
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
                                    td { (day(v.date_created)) }
                                    td { (thousands(v.downloads)) }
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
            }
        }
    };
    page(&state, viewer.as_ref(), &p.full_name, body)
}

/// The package's likes, with a button for an approved viewer or a sign-in link. A server without accounts shows it
/// only for likes made while it had them.
fn like_row(state: &AppState, viewer: Option<&Viewer>, c: &Community, p: &Package) -> Markup {
    let (liked, likes) = state.db.likes(&c.id, &p.full_name, viewer.map(|v| v.user.id)).unwrap_or_else(|e| {
        error!("reading likes failed: {e}");
        (false, 0)
    });
    if likes == 0 && !state.config.sign_in_enabled() {
        return html! {};
    }
    let page = format!("/c/{}/p/{}/{}/", c.id, p.owner, p.name);
    let signin = format!("/signin/?{}", serde_urlencoded::to_string([("next", &page)]).unwrap_or_default());
    html! {
        div.likes {
            (stat(Icon::Like, thousands(likes), "Likes"))
            @match viewer {
                Some(v) if v.active() => {
                    form.inline method="post" action=(state.urls.path(&format!("{page}like"))) {
                        (csrf_field(v))
                        input type="hidden" name="liked" value=(!liked);
                        button.secondary.on[liked] type="submit" aria-pressed=(liked) { @if liked { "Liked" } @else { "Like" } }
                    }
                }
                Some(_) => {}
                None => { @if state.config.sign_in_enabled() { a href=(state.urls.path(&signin)) { "Sign in to like" } } }
            }
        }
    }
}

/// Dependency or incompatibility strings, with icons and links when this community has the package.
fn ref_list(state: &AppState, c: &Community, refs: &[String]) -> Markup {
    html! {
        @if refs.is_empty() {
            p.muted { "Nothing" }
        } @else {
            ul.refs {
                @for s in refs {
                    @let parsed = PackageRef::parse(s);
                    @let found = parsed.as_ref().and_then(|r| c.package(&r.owner, &r.name));
                    @let version = parsed.as_ref().and_then(|r| r.version.as_ref()).map(|(_, v)| v.as_str());
                    li {
                        @match found {
                            Some(p) => {
                                img src=(state.urls.icon(&c.id, &p.owner, &p.name, &p.latest().file.manifest().version_number)) alt="" width="32" height="32" loading="lazy";
                                a href=(state.urls.package_page(&c.id, &p.owner, &p.name)) { (display_name(&p.name)) }
                                @if let Some(v) = version { span.muted { (v) "+" } }
                            }
                            None => {
                                span.noicon {}
                                span { (s) " " span.muted { "(not on this server)" } }
                            }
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
    fn counts_are_compact() {
        assert_eq!(compact(950), "950");
        assert_eq!(compact(1_000), "1K");
        assert_eq!(compact(1_240), "1.2K");
        assert_eq!(compact(3_400_000), "3.4M");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_840), "1,840");
        assert_eq!(thousands(1_500_321), "1,500,321");
    }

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
        assert!(home.text().contains("href=\"http://modhost.test/c/valheim/\">Valheim</a>"));
        let docs = crate::config::DOCS_URL;
        assert!(home.text().contains(&format!("<a href=\"{docs}\">API documentation</a>")));

        let list = s.get("/c/valheim/?q=lib").await.text();
        assert!(list.contains(">Lib</a>") && !list.contains(">Mod</a>"));
        assert!(list.contains("Skipped files") && list.contains("broken.zip"));
        assert!(list.contains("http://modhost.test/c/valheim/api/v1/package-listing-index/"));
        assert!(list.contains(&format!("<a href=\"{docs}#api-v2\">docs</a>")));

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
        assert!(!home.contains("API documentation"));
        assert!(!off.get("/c/valheim/").await.text().contains(">docs</a>"));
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
