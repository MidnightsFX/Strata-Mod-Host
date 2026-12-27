//! The site's modpack pages: a community's modpacks, and one modpack with its README, mods, config files and history.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use maud::{Markup, PreEscaped, html};
use serde::Deserialize;
use tracing::{error, info};

use crate::account::date;
use crate::auth::{MaybeViewer, Viewer, check_form, csrf_field, require, see_other};
use crate::db::{Modpack, ModpackSort};
use crate::index::Community;
use crate::modpacks::{Definition, Diff, Entry, Kind, View, diff};
use crate::pages::{self, human_size, render_markdown};
use crate::server::AppState;
use crate::strata;

const PAGE_SIZE: usize = 50;
/// Revisions shown on a modpack's page, newest first.
const HISTORY: usize = 20;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/c/{c}/modpacks/", get(list_page))
        .route("/c/{c}/modpacks/{owner}/{name}/", get(modpack_page))
        .route("/c/{c}/modpacks/{owner}/{name}/delete", post(delete))
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tab {
    Packages,
    Modpacks,
}

/// Switches between a community's packages and its modpacks; a community without packages has only modpacks.
pub fn tabs(state: &AppState, c: &Community, current: Tab) -> Markup {
    let modpacks = state.db.modpack_count(&c.id).unwrap_or(0);
    html! {
        @if c.serves_packages {
            nav.tabs {
                a href=(state.urls.community_page(&c.id)) aria-current=[(current == Tab::Packages).then_some("page")] {
                    "Packages (" (c.packages.len()) ")"
                }
                a href=(state.urls.modpacks_page(&c.id)) aria-current=[(current == Tab::Modpacks).then_some("page")] {
                    "Modpacks (" (modpacks) ")"
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    q: String,
    sort: Option<String>,
    page: Option<String>,
}

const SORTS: [(&str, &str, ModpackSort); 3] = [
    ("updated", "Recently updated", ModpackSort::Updated),
    ("created", "Newest", ModpackSort::Created),
    ("name", "Name", ModpackSort::Name),
];

async fn list_page(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path(c): Path<String>,
    Query(query): Query<ListQuery>,
) -> Response {
    let index = state.index();
    let Some(community) = index.community(&c) else {
        return pages::not_found(&state, viewer.as_ref(), &format!("There is no community {c}."));
    };
    let (sort_key, _, sort) = SORTS.iter().find(|(k, _, _)| Some(*k) == query.sort.as_deref()).unwrap_or(&SORTS[0]);
    let page = query.page.as_deref().and_then(|p| p.parse().ok()).filter(|&p| p >= 1).unwrap_or(1);
    let (total, packs) = match state.db.modpacks(&c, query.q.trim(), *sort, (page - 1) * PAGE_SIZE, PAGE_SIZE) {
        Ok(found) => found,
        Err(e) => {
            error!("listing modpacks failed: {e}");
            (0, Vec::new())
        }
    };
    let pages = total.div_ceil(PAGE_SIZE).max(1);
    let page_link = |p: usize| {
        let params = [("q", query.q.as_str()), ("sort", sort_key), ("page", &p.to_string())];
        let params: Vec<_> = params.into_iter().filter(|(_, v)| !v.is_empty()).collect();
        format!("{}?{}", state.urls.modpacks_page(&c), serde_urlencoded::to_string(params).unwrap_or_default())
    };

    let body = html! {
        (pages::community_hero(&state, community))
        (tabs(&state, community, Tab::Modpacks))
        p.muted {
            "A modpack is a list of mods at exact versions, with their settings. Subscribe in Strata and it keeps your "
            "profile in step with the pack: new mods are installed, dropped ones removed, and your own changes kept. "
            (pages::docs_link(&state, "#modpacks", "Publishing modpacks"))
        }
        div.toolbar {
            form.search method="get" action=(state.urls.modpacks_page(&c)) {
                input type="search" name="q" value=(query.q) placeholder="Search modpacks" aria-label="Search modpacks";
                select name="sort" aria-label="Sort" onchange="this.form.requestSubmit()" {
                    @for (key, label, _) in SORTS {
                        option value=(key) selected[key == *sort_key] { (label) }
                    }
                }
                button type="submit" { "Search" }
            }
        }
        p.muted { (total) @if total == 1 { " modpack" } @else { " modpacks" } }
        ul.modpacks {
            @for p in &packs {
                li {
                    (pack_icon(&state, p, 56))
                    div {
                        h3 {
                            a href=(state.urls.modpack_page(&c, &p.owner, &p.name)) { (p.name) }
                            " " span.muted { "by " (p.owner) }
                        }
                        @if !p.description.is_empty() { p { (p.description) } }
                        p.meta { "Revision " (p.latest) " · updated " (date(p.updated)) }
                    }
                }
            }
        }
        @if pages > 1 {
            nav.pager {
                @if page > 1 { a href=(page_link(page - 1)) { "← Previous" } }
                span.muted { "Page " (page) " of " (pages) }
                @if page < pages { a href=(page_link(page + 1)) { "Next →" } }
            }
        }
    };
    pages::page(&state, viewer.as_ref(), &format!("{} modpacks", community.name), body)
}

fn package_parts(name: &str) -> (&str, &str) {
    name.rsplit_once('-').unwrap_or(("", name))
}

/// Where a mod comes from, and a link to its page there when there is one.
fn mod_source(state: &AppState, c: &Community, view: &View, m: &Entry) -> (String, Option<String>) {
    let id = &m.id;
    match m.kind {
        Kind::Thunderstore => {
            let (owner, name) = package_parts(id);
            (m.kind.label().into(), Some(format!("https://thunderstore.io/c/{}/p/{owner}/{name}/", c.id)))
        }
        Kind::Nexus => {
            let link = c.nexus_domain.as_ref().map(|domain| format!("https://www.nexusmods.com/{domain}/mods/{id}"));
            (m.kind.label().into(), link)
        }
        Kind::Workshop => {
            (m.kind.label().into(), Some(format!("https://steamcommunity.com/sharedfiles/filedetails/?id={id}")))
        }
        Kind::Modrinth => (m.kind.label().into(), Some(format!("https://modrinth.com/project/{id}"))),
        Kind::Curseforge => (m.kind.label().into(), m.url.clone()),
        Kind::Hexium | Kind::Official => (m.kind.label().into(), None),
        Kind::Custom => {
            let (owner, name) = package_parts(id);
            let source = view.sources.iter().find(|s| s.id == m.source);
            let here = source.is_some_and(|s| s.listing_url.starts_with(&state.urls.community_page(&c.id)));
            let link = here
                .then(|| c.package(owner, name))
                .flatten()
                .map(|p| state.urls.package_page(&c.id, &p.owner, &p.name));
            let label = match source {
                Some(_) if here => format!("{} (this server)", state.config.site_name),
                Some(s) => s.name.clone(),
                None => m.source.clone(),
            };
            (label, link)
        }
    }
}

/// The game a pack is made for, such as "Minecraft 1.21.1 · NeoForge 21.1.268".
fn environment_line(community: &str, environment: &BTreeMap<String, String>) -> Option<String> {
    let mut rest = environment.clone();
    let mut parts = Vec::new();
    match community {
        "minecraft" => {
            if let Some(v) = rest.remove("minecraft") {
                parts.push(format!("Minecraft {v}"));
            }
            if let Some(loader) = rest.remove("loader") {
                let name = match loader.as_str() {
                    "neoforge" => "NeoForge".to_string(),
                    other => capitalized(other),
                };
                parts.push(match rest.remove("loader_version") {
                    Some(v) => format!("{name} {v}"),
                    None => name,
                });
            }
        }
        "conan-exiles" => {
            if let Some(edition) = rest.remove("edition") {
                parts.push(format!("{} edition", capitalized(&edition)));
            }
        }
        "rimworld" => {
            if let Some(v) = rest.remove("version") {
                parts.push(format!("RimWorld {v}"));
            }
        }
        _ => {}
    }
    parts.extend(rest.iter().map(|(k, v)| format!("{k}: {v}")));
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn capitalized(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

fn diff_list(d: &Diff) -> Markup {
    let names = |mods: &[&Entry]| mods.iter().map(|m| m.label().to_string()).collect::<Vec<_>>().join(", ");
    html! {
        ul.diff {
            @if !d.added.is_empty() { li { "Added " (names(&d.added)) } }
            @if !d.removed.is_empty() { li { "Removed " (names(&d.removed)) } }
            @for (old, new) in &d.updated { li { "Updated " (new.label()) " " (old.version) " → " (new.version) } }
            @if !d.switched_on.is_empty() { li { "Switched on " (names(&d.switched_on)) } }
            @if !d.switched_off.is_empty() { li { "Switched off " (names(&d.switched_off)) } }
            @if d.reordered { li { "Changed the load order" } }
            @for (name, old, new) in &d.environment {
                li { "Changed " (name) " " (old.unwrap_or("(none)")) " → " (new.unwrap_or("(none)")) }
            }
            @if !d.files_changed.is_empty() { li { "Changed settings in " (d.files_changed.join(", ")) } }
            @if !d.files_added.is_empty() { li { "Added settings files " (d.files_added.join(", ")) } }
            @if !d.files_removed.is_empty() { li { "Stopped sharing " (d.files_removed.join(", ")) } }
        }
    }
}

/// The modpack's icon, or its first letter on a tile for one without.
fn pack_icon(state: &AppState, pack: &Modpack, size: u32) -> Markup {
    html! {
        @if pack.icon.is_empty() {
            span.pack-icon aria-hidden="true" {
                (pack.name.chars().next().unwrap_or('?').to_ascii_uppercase())
            }
        } @else {
            img.pack-icon src=(state.urls.blob(&pack.icon)) alt="" width=(size) height=(size) loading="lazy";
        }
    }
}

fn can_manage(viewer: Option<&Viewer>, pack: &Modpack) -> bool {
    viewer.is_some_and(|v| v.is_admin || v.member_of(&pack.owner))
}

async fn modpack_page(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path((c, owner, name)): Path<(String, String, String)>,
) -> Response {
    let index = state.index();
    let Some(community) = index.community(&c) else {
        return pages::not_found(&state, viewer.as_ref(), &format!("There is no community {c}."));
    };
    let found = state.db.modpack(&c, &owner, &name).and_then(|p| match p {
        Some(p) => Ok(Some((state.db.revisions(p.id, 0, HISTORY + 1)?, state.db.modpack_readme(p.id)?, p))),
        None => Ok(None),
    });
    let (revisions, readme, pack) = match found {
        Ok(Some(found)) => found,
        Ok(None) => {
            return pages::not_found(
                &state,
                viewer.as_ref(),
                &format!("{} has no modpack {owner}/{name}.", community.name),
            );
        }
        Err(e) => {
            error!("reading a modpack failed: {e}");
            let text = "Please try again.";
            return pages::message(&state, viewer.as_ref(), StatusCode::INTERNAL_SERVER_ERROR, "Modpack", text);
        }
    };
    let defs: Vec<Option<View>> = revisions.iter().map(|r| Definition::stored(&r.definition)).collect();
    let Some(Some(latest)) = defs.first() else {
        return pages::message(
            &state,
            viewer.as_ref(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "Modpack",
            "Its revisions cannot be read.",
        );
    };
    let manage = viewer.as_ref().filter(|v| can_manage(Some(v), &pack));
    let total_size: u64 = latest.config.iter().map(|f| f.size).sum();

    let body = html! {
        nav.crumbs {
            a href=(state.urls.community_page(&c)) { (community.name) } " › "
            a href=(state.urls.modpacks_page(&c)) { "Modpacks" } " › "
            span { (pack.name) }
        }
        header.pkg-head {
            (pack_icon(&state, &pack, 128))
            div {
                h1 { (pack.name) }
                p.by { "by " (pack.owner) }
                @if !pack.description.is_empty() { p.desc { (pack.description) } }
                p.actions {
                    @if community.strata_modpacks {
                        a.button href=(strata::modpack_link(&state, &c, &pack.owner, &pack.name))
                            title="Opens Strata, which makes a profile that follows this modpack" { "Subscribe in Strata" }
                    }
                    span.muted { "Revision " (pack.latest) " · updated " (date(pack.updated)) }
                }
                @if let Some(line) = environment_line(&c, &latest.environment) { p { "For " (line) } }
            }
        }
        @if !readme.is_empty() {
            section.markdown { (PreEscaped(render_markdown(&readme))) }
            hr;
        }
        details.panel {
            summary { h2 { "Mods (" (latest.mods.len()) ")" } }
            @if latest.mods.is_empty() {
                p.muted { "None." }
            } @else {
                @if latest.ordered { p.muted { "Mods load in this order." } }
                table.mods {
                    thead { tr { @if latest.ordered { th { "#" } } th { "Mod" } th { "Version" } th { "From" } } }
                    tbody {
                        @for (i, m) in latest.mods.iter().enumerate() {
                            @let (source, link) = mod_source(&state, community, latest, m);
                            tr {
                                @if latest.ordered { td.muted { (i + 1) } }
                                td {
                                    @match link {
                                        Some(href) => { a href=(href) rel="nofollow noopener" { (m.label()) } }
                                        None => { (m.label()) }
                                    }
                                    @if !m.enabled { " " span.tag { "Off" } }
                                }
                                td { (m.version) }
                                td { (source) }
                            }
                        }
                    }
                }
            }
        }
        details.panel {
            summary { h2 { "Settings files (" (latest.config.len()) ")" } }
            @if latest.config.is_empty() {
                p.muted { "The modpack shares no settings." }
            } @else {
                p.muted { "Subscribers get these files. A setting they changed themselves is kept unless the pack changes it too. " (human_size(total_size)) " in all." }
                ul.files {
                    @for f in &latest.config {
                        li { code { (community.modpacks.relative(&f.path)) } " " span.muted { (human_size(f.size)) } }
                    }
                }
            }
        }
        details.panel {
            summary { h2 { "History" } }
            @for (i, r) in revisions.iter().take(HISTORY).enumerate() {
                div.revision {
                    h3 { "Revision " (r.revision) " " span.muted { (date(r.created)) " by " (r.created_by) } }
                    @if !r.changelog.is_empty() { div.markdown { (PreEscaped(render_markdown(&r.changelog))) } }
                    @match (defs.get(i).and_then(Option::as_ref), defs.get(i + 1).and_then(Option::as_ref)) {
                        (Some(new), Some(old)) => {
                            @let d = diff(old, new);
                            @if d.is_empty() { p.muted { "No changes to mods or settings." } } @else { (diff_list(&d)) }
                        }
                        (Some(new), None) if r.revision == 1 => {
                            p.muted { "First revision: " (new.mods.len()) " mods, " (new.config.len()) " settings files." }
                        }
                        _ => {}
                    }
                }
            }
            @if pack.latest as usize > HISTORY { p.muted { "Older revisions are available through the API." } }
        }
        @if let Some(v) = manage {
            details.remove {
                summary { "Delete modpack" }
                form method="post" action=(state.urls.path(&format!("/c/{c}/modpacks/{}/{}/delete", pack.owner, pack.name))) {
                    (csrf_field(v))
                    p.muted { "Subscribers keep their profiles as they are; they just stop getting updates." }
                    button.danger type="submit" { "Delete " (pack.name) " and all its revisions" }
                }
            }
        }
    };
    pages::page(&state, viewer.as_ref(), &format!("{}/{}", pack.owner, pack.name), body)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CsrfForm {
    csrf: String,
}

async fn delete(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path((c, owner, name)): Path<(String, String, String)>,
    headers: HeaderMap,
    Form(form): Form<CsrfForm>,
) -> Response {
    let viewer = match require(&state, viewer, &format!("/c/{c}/modpacks/{owner}/{name}/")) {
        Ok(v) => v,
        Err(res) => return res,
    };
    if let Err(res) = check_form(&state, &headers, Some(&viewer), &form.csrf) {
        return res;
    }
    let pack = match state.db.modpack(&c, &owner, &name) {
        Ok(Some(p)) => p,
        Ok(None) => return pages::not_found(&state, Some(&viewer), "There is no such modpack."),
        Err(e) => {
            error!("reading a modpack failed: {e}");
            return pages::message(
                &state,
                Some(&viewer),
                StatusCode::INTERNAL_SERVER_ERROR,
                "Modpack",
                "Please try again.",
            );
        }
    };
    if !can_manage(Some(&viewer), &pack) {
        let text = "Only the team's members can delete its modpacks.";
        return pages::message(&state, Some(&viewer), StatusCode::FORBIDDEN, "Modpack", text);
    }
    if let Err(e) = state.db.delete_modpack(pack.id) {
        error!("deleting a modpack failed: {e}");
        return pages::message(
            &state,
            Some(&viewer),
            StatusCode::INTERNAL_SERVER_ERROR,
            "Modpack",
            "Please try again.",
        );
    }
    info!(username = %viewer.user.username, "modpack {}/{} in {c} deleted", pack.owner, pack.name);
    see_other(&state, &format!("/c/{c}/modpacks/"), Vec::new())
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use serde_json::{Value, json};

    use crate::auth::hash_secret;
    use crate::config::{CommunityConfig, Publisher};
    use crate::db::{TokenScope, UserState};
    use crate::index::sha256_hex;
    use crate::modpacks::tests::{TOKEN, definition, file, listed_mod, push, push_as, put_blob, server};
    use crate::testutil::*;

    #[tokio::test]
    async fn pages_show_mods_settings_and_history() {
        let s = server().await;
        let own = json!({"id": "here", "name": "Here", "listing_url": "http://modhost.test/c/valheim/api/v1/package-listing-index/", "api_base": "http://modhost.test"});
        let ui = json!({"source": "nexus", "name": "Ui", "display_name": "Better UI", "version": "1", "mod_id": 189, "file_id": 4, "enabled": true});
        let mine = json!({"source": "here", "name": "Team-Old", "version": "1.0.0", "enabled": false});
        let (cfg1, cfg2) = (b"a = 1\n".to_vec(), b"a = 2\n".to_vec());
        for bytes in [&cfg1, &cfg2] {
            put_blob(&s, TOKEN, &sha256_hex(bytes), bytes.clone()).await;
        }
        let mut r1 =
            definition(json!([mine, listed_mod("A-B", "1"), ui]), json!([file("BepInEx/config/a.cfg", &cfg1)]));
        r1["sources"] = json!([own]);
        assert_eq!(push(&s, None, r1.clone()).await.status, StatusCode::CREATED);
        let mut r2 = definition(json!([mine, listed_mod("A-B", "2")]), json!([file("BepInEx/config/a.cfg", &cfg2)]));
        r2["sources"] = json!([own]);
        assert_eq!(push(&s, Some(1), r2).await.status, StatusCode::CREATED);

        let list = s.get("/c/valheim/modpacks/").await.text();
        assert!(list.contains(">Pack</a>") && list.contains("Revision 2"), "{list}");
        assert!(s.get("/c/valheim/").await.text().contains("Modpacks (1)"));
        assert!(s.get("/").await.text().contains("1<span class=\"sr\"> Modpacks</span>"));
        assert!(s.get("/c/valheim/modpacks/?q=nothing").await.text().contains("0 modpacks"));

        let page = s.get("/c/valheim/modpacks/Team/Pack/").await.text();
        let link =
            "strata://modpack?server=http%3A%2F%2Fmodhost.test&amp;community=valheim&amp;owner=Team&amp;name=Pack";
        assert!(page.contains(link), "{page}");
        assert!(
            page.contains("href=\"http://modhost.test/c/valheim/p/Team/Old/\""),
            "a mod on this server links to it"
        );
        assert!(page.contains("https://thunderstore.io/c/valheim/p/A/B/"));
        assert!(page.contains("Strata Mod Host (this server)"));
        assert!(page.contains("Updated A-B 1 → 2"), "{page}");
        assert!(page.contains("Removed Better UI"));
        assert!(page.contains("Changed settings in BepInEx/config/a.cfg"));
        assert!(page.contains("First revision: 3 mods, 1 settings files."));
        assert!(page.contains("<code>a.cfg</code>"));
        for title in ["Mods (2)", "Settings files (1)", "History"] {
            let collapsed = format!("<details class=\"panel\"><summary><h2>{title}</h2></summary>");
            assert!(page.contains(&collapsed), "{title} starts collapsed: {page}");
        }
        assert!(!page.contains("Delete modpack"), "visitors cannot delete");
        assert_eq!(s.get("/c/valheim/modpacks/Team/Nope/").await.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_readme_shows_on_the_page() {
        let s = server().await;
        let uri = "/api/v2/communities/valheim/modpacks/Team/Pack";
        let body = |base: Option<i64>, readme: &str| json!({"base_revision": base, "definition": definition(json!([]), json!([])), "readme": readme});
        let long = push_as(&s, uri, TOKEN, body(None, &"a".repeat(100_001))).await;
        assert_eq!(long.status, StatusCode::BAD_REQUEST, "{}", long.text());
        assert!(long.json()["error"].as_str().unwrap().contains("README is at most 100000"));

        let readme = "# Cozy\n\nBuild **slowly**.\n<script>alert(1)</script>";
        assert_eq!(push_as(&s, uri, TOKEN, body(None, readme)).await.status, StatusCode::CREATED);
        let page = s.get("/c/valheim/modpacks/Team/Pack/").await.text();
        assert!(page.contains("<h1>Cozy</h1>") && page.contains("<strong>slowly</strong>"), "{page}");
        assert!(!page.contains("alert(1)"), "the README is sanitized");
        assert!(s.get(uri).await.json().get("readme").is_none(), "what subscribers poll stays small");

        assert_eq!(push(&s, Some(1), definition(json!([]), json!([]))).await.status, StatusCode::CREATED);
        assert!(
            s.get("/c/valheim/modpacks/Team/Pack/").await.text().contains("<h1>Cozy</h1>"),
            "a push without one keeps it"
        );
        assert_eq!(push_as(&s, uri, TOKEN, body(Some(2), "")).await.status, StatusCode::CREATED);
        assert!(!s.get("/c/valheim/modpacks/Team/Pack/").await.text().contains("Cozy"), "an empty one removes it");
    }

    #[tokio::test]
    async fn icons_show_on_the_list_and_the_page() {
        let s = server().await;
        assert_eq!(push(&s, None, definition(json!([]), json!([]))).await.status, StatusCode::CREATED);
        let tile = r#"<span class="pack-icon" aria-hidden="true">P</span>"#;
        assert!(s.get("/c/valheim/modpacks/").await.text().contains(tile), "a lettered tile without one");
        assert!(s.get("/c/valheim/modpacks/Team/Pack/").await.text().contains(tile));

        let icon = png(256, 256);
        let sha = sha256_hex(&icon);
        put_blob(&s, TOKEN, &sha, icon).await;
        let uri = "/api/v2/communities/valheim/modpacks/Team/Pack";
        let body = json!({"base_revision": 1, "definition": definition(json!([]), json!([])), "icon": sha});
        assert_eq!(push_as(&s, uri, TOKEN, body).await.status, StatusCode::CREATED);
        let img = format!(r#"<img class="pack-icon" src="http://modhost.test/api/v2/blobs/{sha}""#);
        let list = s.get("/c/valheim/modpacks/").await.text();
        assert!(list.contains(&img) && list.contains(r#"width="56""#), "{list}");
        let page = s.get("/c/valheim/modpacks/Team/Pack/").await.text();
        assert!(page.contains(&img) && page.contains(r#"width="128""#), "{page}");
    }

    /// A server where Team publishes, with the given communities configured beside the packages in `files`.
    async fn server_with(communities: Vec<CommunityConfig>, files: &[(&str, Vec<u8>)]) -> TestServer {
        TestServer::new(
            |c| {
                c.publishers =
                    vec![Publisher { name: "team".into(), token: TOKEN.into(), owners: vec!["Team".into()] }];
                c.communities = communities;
            },
            files,
        )
        .await
    }

    fn configured(id: &str) -> CommunityConfig {
        CommunityConfig { identifier: id.into(), ..Default::default() }
    }

    async fn push_to(s: &TestServer, c: &str, base: Option<i64>, definition: Value) {
        let uri = format!("/api/v2/communities/{c}/modpacks/Team/Pack");
        let res = push_as(s, &uri, TOKEN, json!({"base_revision": base, "definition": definition})).await;
        assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    }

    #[tokio::test]
    async fn the_subscribe_button_follows_strata_modpacks() {
        let quiet = CommunityConfig { strata_modpacks: Some(false), ..configured("valheim") };
        let s = server_with(
            vec![quiet, configured("minecraft"), configured("skyrim-special-edition")],
            &[
                ("valheim/Team-Thing-1.0.0.zip", package_zip("Thing", "1.0.0", &[])),
                ("lethal-company/Team-Thing-1.0.0.zip", package_zip("Thing", "1.0.0", &[])),
                ("v-rising/Team-Thing-1.0.0.zip", package_zip("Thing", "1.0.0", &[])),
                ("hades-ii/Team-Thing-1.0.0.zip", package_zip("Thing", "1.0.0", &[])),
            ],
        )
        .await;
        for c in ["lethal-company", "valheim"] {
            push_to(&s, c, None, json!({"format": 1, "community": c, "mods": []})).await;
            let page = s.get(&format!("/c/{c}/modpacks/Team/Pack/")).await.text();
            assert!(page.contains("<h1>Pack") && !page.contains("Subscribe in Strata"), "{c}");
        }
        for c in ["minecraft", "v-rising", "hades-ii", "skyrim-special-edition"] {
            push_to(&s, c, None, json!({"format": 2, "community": c, "mods": []})).await;
            let page = s.get(&format!("/c/{c}/modpacks/Team/Pack/")).await.text();
            assert!(
                page.contains(&format!("strata://modpack?server=http%3A%2F%2Fmodhost.test&amp;community={c}")),
                "{c}"
            );
        }
    }

    #[tokio::test]
    async fn format_2_pages_show_links_environment_and_order() {
        let s = server_with(vec![configured("minecraft"), configured("conan-exiles")], &[]).await;
        let cfg = b"x = 1\n".to_vec();
        put_blob(&s, TOKEN, &sha256_hex(&cfg), cfg.clone()).await;
        let sodium = json!({"source": "modrinth", "id": "AANobbMI", "file": "tFw0iWAk", "version": "0.6.0", "name": "Sodium", "enabled": true});
        let jei = json!({"source": "curseforge", "id": "238222", "file": "5846880", "version": "19.21", "name": "JEI", "enabled": true,
            "url": "https://www.curseforge.com/minecraft/mc-mods/jei"});
        let pack = |mods: Value| {
            json!({"format": 2, "community": "minecraft", "ordered": true, "mods": mods,
                "environment": {"minecraft": "1.21.1", "loader": "neoforge", "loader_version": "21.1.268"},
                "config": [file("config/jei/jei-client.ini", &cfg)]})
        };
        push_to(&s, "minecraft", None, pack(json!([sodium, jei]))).await;
        push_to(&s, "minecraft", Some(1), pack(json!([jei, sodium]))).await;
        let page = s.get("/c/minecraft/modpacks/Team/Pack/").await.text();
        assert!(page.contains("For Minecraft 1.21.1 · NeoForge 21.1.268"), "{page}");
        assert!(page.contains("href=\"https://modrinth.com/project/AANobbMI\""));
        assert!(page.contains("href=\"https://www.curseforge.com/minecraft/mc-mods/jei\""));
        assert!(page.contains("Mods load in this order.") && page.contains("Changed the load order"));
        assert!(page.find(">JEI<").unwrap() < page.find(">Sodium<").unwrap(), "listed in load order");
        assert!(page.contains("<code>jei/jei-client.ini</code>"));
        assert!(page.contains("Subscribe in Strata"));

        let pippi =
            json!({"source": "workshop", "id": "880454836", "version": "1733400000", "name": "Pippi", "enabled": true});
        let conan =
            json!({"format": 2, "community": "conan-exiles", "environment": {"edition": "enhanced"}, "mods": [pippi]});
        push_to(&s, "conan-exiles", None, conan).await;
        let page = s.get("/c/conan-exiles/modpacks/Team/Pack/").await.text();
        assert!(page.contains("For Enhanced edition"), "{page}");
        assert!(page.contains("href=\"https://steamcommunity.com/sharedfiles/filedetails/?id=880454836\""));
        assert!(page.contains("Steam Workshop") && !page.contains("Mods load in this order."));
    }

    #[tokio::test]
    async fn a_format_1_pack_pushed_again_in_format_2_shows_no_changes() {
        let s = server().await;
        let cfg = b"a = 1\n".to_vec();
        put_blob(&s, TOKEN, &sha256_hex(&cfg), cfg.clone()).await;
        let ui = json!({"source": "nexus", "name": "Ui", "display_name": "Better UI", "version": "1", "mod_id": 189, "file_id": 4, "enabled": true});
        assert_eq!(
            push(
                &s,
                None,
                definition(json!([listed_mod("A-B", "1"), ui]), json!([file("BepInEx/config/a.cfg", &cfg)]))
            )
            .await
            .status,
            StatusCode::CREATED
        );
        let v2 = json!({"format": 2, "community": "valheim", "mods": [
            {"source": "thunderstore", "id": "A-B", "version": "1", "enabled": true},
            {"source": "nexus", "id": "189", "file": "4", "name": "Better UI", "version": "1", "enabled": true}
        ], "config": [file("BepInEx/config/a.cfg", &cfg)]});
        assert_eq!(push(&s, Some(1), v2).await.status, StatusCode::CREATED);
        let page = s.get("/c/valheim/modpacks/Team/Pack/").await.text();
        assert!(page.contains("Revision 2") && page.contains("No changes to mods or settings."), "{page}");
        assert!(page.contains("href=\"https://www.nexusmods.com/valheim/mods/189\""), "{page}");
    }

    #[tokio::test]
    async fn modpacks_only_communities_have_no_packages() {
        let s = TestServer::new(
            |c| {
                accounts_on(c);
                c.publishers =
                    vec![Publisher { name: "team".into(), token: TOKEN.into(), owners: vec!["Team".into()] }];
                c.communities = vec![
                    configured("minecraft"),
                    CommunityConfig { packages: Some(true), ..configured("conan-exiles") },
                ];
            },
            &[],
        )
        .await;
        let to_modpacks = s.get("/c/minecraft/").await;
        assert_eq!(to_modpacks.status, StatusCode::SEE_OTHER);
        assert_eq!(to_modpacks.location(), "http://modhost.test/c/minecraft/modpacks/");
        let list = s.get("/c/minecraft/modpacks/").await.text();
        assert!(list.contains("<h1>Minecraft</h1>") && !list.contains("Packages ("), "{list}");
        for v1 in ["/c/minecraft/api/v1/package-listing-index/", "/c/minecraft/api/v1/package/"] {
            assert_eq!(s.get(v1).await.status, StatusCode::NOT_FOUND, "{v1}");
        }
        let refused = s.publish_with_token("minecraft", TOKEN, package_zip("Mod", "1.0.0", &[])).await;
        assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.text());
        assert!(!s.packages().join("minecraft").exists(), "publishing makes no folder");
        let me = s.account("me", UserState::Active);
        assert_eq!(s.get_as("/c/minecraft/upload/", &me).await.status, StatusCode::NOT_FOUND);
        let choose = s.get_as("/upload/", &me).await.text();
        assert!(choose.contains("Conan Exiles") && !choose.contains("Minecraft"), "{choose}");

        let taken = s.publish_with_token("conan-exiles", TOKEN, package_zip("Mod", "1.0.0", &[])).await;
        assert_eq!(taken.status, StatusCode::CREATED, "packages: true takes packages before the folder exists");
        assert!(s.get("/c/conan-exiles/").await.text().contains("Packages (1)"));
    }

    #[tokio::test]
    async fn members_delete_and_teams_keep_their_modpacks() {
        let s = TestServer::new(
            |c| {
                accounts_on(c);
                c.publishers = vec![Publisher { name: "ci".into(), token: TOKEN.into(), owners: vec!["*".into()] }];
            },
            &[("valheim/Team-Old-1.0.0.zip", package_zip("Old", "1.0.0", &[]))],
        )
        .await;
        let me = s.account("me", UserState::Active);
        let other = s.account("other", UserState::Active);
        s.post_form("/teams", Some(&me), &[("name", "Crew")]).await;
        let token = "mh_mine-0000000000000000";
        s.state.db.create_scoped_token(me.user_id, &hash_secret(token), "Strata", TokenScope::Modpacks).unwrap();
        let d = json!({"base_revision": null, "definition": definition(json!([]), json!([]))});
        assert_eq!(
            push_as(&s, "/api/v2/communities/valheim/modpacks/Crew/Pack", token, d.clone()).await.status,
            StatusCode::CREATED
        );
        assert_eq!(
            push_as(&s, "/api/v2/communities/valheim/modpacks/Solo/Kit", TOKEN, d).await.status,
            StatusCode::CREATED
        );

        let team = s.get_as("/teams/Crew/", &me).await.text();
        assert!(team.contains("href=\"http://modhost.test/c/valheim/modpacks/Crew/Pack/\""), "{team}");
        let account = s.get_as("/account/", &me).await.text();
        assert!(account.contains("<td>Strata</td><td>Modpacks</td>"), "{account}");

        let taken = s.post_form("/teams", Some(&other), &[("name", "solo")]).await;
        assert!(
            taken.location().ends_with("n=team-reserved#teams"),
            "a modpack owner's name is reserved: {}",
            taken.location()
        );

        let delete_team = s.post_form("/teams/Crew/delete", Some(&me), &[]).await;
        assert!(delete_team.location().ends_with("n=has-packages"), "{}", delete_team.location());

        let page = "/c/valheim/modpacks/Crew/Pack/";
        assert!(s.get_as(page, &me).await.text().contains("Delete modpack"));
        assert!(!s.get_as(page, &other).await.text().contains("Delete modpack"));
        let refused = s.post_form("/c/valheim/modpacks/Crew/Pack/delete", Some(&other), &[]).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN);
        let signed_out = s.post_form("/c/valheim/modpacks/Crew/Pack/delete", None, &[]).await;
        assert!(signed_out.location().contains("/signin/"), "{}", signed_out.location());
        let deleted = s.post_form("/c/valheim/modpacks/Crew/Pack/delete", Some(&me), &[]).await;
        assert_eq!(deleted.location(), "http://modhost.test/c/valheim/modpacks/");
        assert_eq!(s.get(page).await.status, StatusCode::NOT_FOUND);
        assert!(s.post_form("/teams/Crew/delete", Some(&me), &[]).await.location().ends_with("n=team-deleted#teams"));
    }
}
