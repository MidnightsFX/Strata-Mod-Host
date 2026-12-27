//! Modpacks: numbered revisions of a list of mods (on this server, another mod server, or one of the sources every
//! client knows, each at an exact version) and of config files. Strata subscribes a profile to
//! one and applies each new revision, removals included; an author's Strata pushes a revision whenever their
//! profile changes. Config files are stored once by their sha256 (`<data_dir>/blobs/`), so a push uploads only the
//! files that changed and a subscriber downloads only those.
//!
//! Definitions come in two formats. Format 1 holds Thunderstore-style packages and Nexus mods; format 2 adds Steam
//! Workshop, CurseForge, Modrinth and official entries, a load order and the game's environment. Both are stored as
//! sent and read into one [`View`] for the pages and [`diff`].

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::account::is_team_name;
use crate::config::Config;
use crate::db::{Modpack, ModpackSort, NewRevision, PushError, Revision};
use crate::images;
use crate::index::{api_date, sha256_hex};
use crate::manifest::is_name;
use crate::publish::{Uploader, authenticate};
use crate::server::{AppState, write_atomic};
use crate::urls::Urls;
use crate::v2::{ApiError, find_community};

/// Names a custom source may not take: the kinds every client knows, and names Strata uses itself.
const RESERVED_SOURCES: &[&str] =
    &["thunderstore", "hexium", "nexus", "workshop", "curseforge", "modrinth", "official", "local", "custom"];
/// What a community that is not a known Strata game holds: format 1's kinds and BepInEx's settings folder.
pub const DEFAULT_KINDS: [Kind; 4] = [Kind::Thunderstore, Kind::Hexium, Kind::Nexus, Kind::Custom];
pub const DEFAULT_CONFIG_DIR: &str = "BepInEx/config/";
/// The settings files a modpack may share. Anything else under a settings folder (caches, per-character data) is
/// not shared; Strata narrows this further per game.
const CONFIG_EXTENSIONS: &[&str] = &["cfg", "ini", "json", "json5", "toml", "properties", "yml", "yaml", "txt", "xml"];
const MAX_MODS: usize = 1000;
const MAX_FILES: usize = 2000;
pub const MAX_FILE: usize = 8 << 20;
const MAX_TOTAL: u64 = 64 << 20;
const MAX_ENVIRONMENT: usize = 16;
/// The manifest's limit for a package description.
const MAX_DESCRIPTION: usize = 250;
const MAX_CHANGELOG: usize = 10_000;
/// Well under the push's 2 MB body limit even when JSON escaping doubles it.
const MAX_README: usize = 100_000;
/// Listings show up to 100 icons at once.
const MAX_ICON: usize = 512 << 10;
const MAX_ICON_SIDE: u32 = 1024;
const MAX_PER_PAGE: usize = 100;

/// Where a mod comes from. `Custom` is a Thunderstore-style source the definition lists in `sources`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Thunderstore,
    Hexium,
    Nexus,
    Custom,
    Workshop,
    Curseforge,
    Modrinth,
    Official,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Thunderstore => "thunderstore",
            Kind::Hexium => "hexium",
            Kind::Nexus => "nexus",
            Kind::Custom => "custom",
            Kind::Workshop => "workshop",
            Kind::Curseforge => "curseforge",
            Kind::Modrinth => "modrinth",
            Kind::Official => "official",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Thunderstore => "Thunderstore",
            Kind::Hexium => "Hexium",
            Kind::Nexus => "Nexus Mods",
            Kind::Custom => "Mod server",
            Kind::Workshop => "Steam Workshop",
            Kind::Curseforge => "CurseForge",
            Kind::Modrinth => "Modrinth",
            Kind::Official => "Official",
        }
    }

    /// The kind a definition's `source` names by itself; `None` for the definition's own sources.
    fn named(source: &str) -> Option<Kind> {
        [
            Kind::Thunderstore,
            Kind::Hexium,
            Kind::Nexus,
            Kind::Workshop,
            Kind::Curseforge,
            Kind::Modrinth,
            Kind::Official,
        ]
        .into_iter()
        .find(|k| k.as_str() == source)
    }

    fn in_format_1(self) -> bool {
        matches!(self, Kind::Thunderstore | Kind::Hexium | Kind::Nexus | Kind::Custom)
    }

    /// Thunderstore-style kinds name a package `Owner-Name`.
    fn is_package(self) -> bool {
        matches!(self, Kind::Thunderstore | Kind::Hexium | Kind::Custom)
    }

    fn id_ok(self, id: &str) -> bool {
        match self {
            Kind::Thunderstore | Kind::Hexium | Kind::Custom => is_package_name(id),
            Kind::Nexus | Kind::Workshop | Kind::Curseforge => is_number(id),
            Kind::Modrinth => is_base62(id),
            Kind::Official => {
                (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            }
        }
    }

    /// Whether an entry names the exact file to download. Workshop items cannot be pinned and official content is
    /// not downloaded.
    fn takes_file(self) -> bool {
        matches!(self, Kind::Nexus | Kind::Curseforge | Kind::Modrinth)
    }

    fn file_ok(self, file: &str) -> bool {
        match self {
            Kind::Modrinth => is_base62(file),
            _ => is_number(file),
        }
    }

    /// The hosts an entry's `url` may point at.
    fn sites(self) -> &'static [&'static str] {
        match self {
            Kind::Thunderstore => &["thunderstore.io"],
            Kind::Nexus => &["nexusmods.com", "www.nexusmods.com"],
            Kind::Workshop => &["steamcommunity.com"],
            Kind::Curseforge => &["curseforge.com", "www.curseforge.com"],
            Kind::Modrinth => &["modrinth.com"],
            Kind::Hexium | Kind::Custom | Kind::Official => &[],
        }
    }
}

/// What identifies a mod across revisions, in either format. Strata uses the same rule. A Nexus page's slot sets
/// its files apart, since a Skyrim profile often uses a page's main file and its patches together.
fn key(kind: Kind, id: &str, slot: Option<&str>) -> String {
    match (kind, slot) {
        (Kind::Thunderstore | Kind::Hexium | Kind::Custom, _) => id.to_lowercase(),
        (Kind::Official, _) => format!("official:{}", id.to_lowercase()),
        (Kind::Nexus, Some(slot)) => format!("nexus:{id}:{slot}"),
        (Kind::Nexus | Kind::Workshop | Kind::Curseforge | Kind::Modrinth, _) => format!("{}:{id}", kind.as_str()),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackRules {
    pub formats: Vec<u32>,
    pub mod_kinds: Vec<Kind>,
    pub config_dirs: Vec<String>,
    /// The longest README a push may carry, in characters. Clients read its absence as a server
    /// that takes none.
    pub max_readme: usize,
    /// The largest icon a modpack may have, in bytes. Clients read its absence as a server that takes none.
    pub max_icon: usize,
}

impl PackRules {
    /// Format 1 where every kind fits it; format 2 where Strata follows the community's modpacks.
    pub fn new(mod_kinds: Vec<Kind>, config_dirs: Vec<String>, strata_modpacks: bool) -> PackRules {
        let mut formats = Vec::new();
        if mod_kinds.iter().all(|k| k.in_format_1()) {
            formats.push(1);
        }
        if strata_modpacks {
            formats.push(2);
        }
        PackRules { formats, mod_kinds, config_dirs, max_readme: MAX_README, max_icon: MAX_ICON }
    }

    /// A path relative to the settings folder it sits in.
    pub fn relative<'a>(&self, path: &'a str) -> &'a str {
        self.config_dirs.iter().find_map(|d| path.strip_prefix(d.as_str())).unwrap_or(path)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct V1 {
    pub format: u32,
    pub community: String,
    #[serde(default)]
    pub sources: Vec<Source>,
    pub mods: Vec<ModV1>,
    #[serde(default)]
    pub config: Vec<ConfigFile>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModV1 {
    pub source: String,
    /// `Owner-Name`; for the `nexus` source, the folder the mod is installed in.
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

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct V2 {
    pub format: u32,
    pub community: String,
    #[serde(default)]
    pub ordered: bool,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    #[serde(default)]
    pub sources: Vec<Source>,
    pub mods: Vec<ModV2>,
    #[serde(default)]
    pub config: Vec<ConfigFile>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModV2 {
    pub source: String,
    pub id: String,
    pub version: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// A mod source other than the reserved ones. Its id is only a name inside this definition; subscribers recognise
/// the source by `listing_url`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub listing_url: String,
    pub api_base: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    /// Relative to the profile, with `/`, under one of the community's settings folders.
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug)]
pub enum Definition {
    V1(V1),
    V2(V2),
}

impl Definition {
    fn format_of(value: &Value) -> Result<u32, String> {
        match value.get("format").and_then(Value::as_u64) {
            Some(n @ (1 | 2)) => Ok(n as u32),
            Some(n) => Err(format!("format {n} is not understood; this server reads formats 1 and 2")),
            None => Err("a definition needs its format".into()),
        }
    }

    /// Reads a definition of either format without checking its contents.
    fn read(value: Value) -> Result<Definition, String> {
        let parsed = match Self::format_of(&value)? {
            1 => serde_json::from_value(value).map(Definition::V1),
            _ => serde_json::from_value(value).map(Definition::V2),
        };
        parsed.map_err(|e| e.to_string())
    }

    /// A stored revision's definition, or `None` when it cannot be read.
    pub fn stored(json: &str) -> Option<View> {
        let value = serde_json::from_str(json).ok()?;
        Self::read(value).ok().map(|d| d.view())
    }

    fn to_json(&self) -> String {
        match self {
            Definition::V1(d) => serde_json::to_string(d),
            Definition::V2(d) => serde_json::to_string(d),
        }
        .expect("definitions serialize")
    }

    fn config(&self) -> &[ConfigFile] {
        match self {
            Definition::V1(d) => &d.config,
            Definition::V2(d) => &d.config,
        }
    }

    fn view(&self) -> View {
        match self {
            Definition::V1(d) => View {
                ordered: false,
                environment: BTreeMap::new(),
                sources: d.sources.clone(),
                mods: d
                    .mods
                    .iter()
                    .map(|m| {
                        let kind = v1_kind(&m.source);
                        let id = v1_id(m, kind);
                        let name = match kind {
                            Kind::Nexus => Some(m.display_name.clone().unwrap_or_else(|| m.name.clone())),
                            _ => m.display_name.clone(),
                        };
                        Entry {
                            key: key(kind, &id, None),
                            kind,
                            source: m.source.clone(),
                            id,
                            file: m.file_id.map(|f| f.to_string()),
                            version: m.version.clone(),
                            enabled: m.enabled,
                            name,
                            url: None,
                        }
                    })
                    .collect(),
                config: d.config.clone(),
            },
            Definition::V2(d) => View {
                ordered: d.ordered,
                environment: d.environment.clone(),
                sources: d.sources.clone(),
                mods: d
                    .mods
                    .iter()
                    .map(|m| {
                        let kind = Kind::named(&m.source).unwrap_or(Kind::Custom);
                        Entry {
                            key: key(kind, &m.id, m.slot.as_deref()),
                            kind,
                            source: m.source.clone(),
                            id: m.id.clone(),
                            file: m.file.clone(),
                            version: m.version.clone(),
                            enabled: m.enabled,
                            name: m.name.clone(),
                            url: m.url.clone(),
                        }
                    })
                    .collect(),
                config: d.config.clone(),
            },
        }
    }
}

fn v1_kind(source: &str) -> Kind {
    match source {
        "thunderstore" => Kind::Thunderstore,
        "hexium" => Kind::Hexium,
        "nexus" => Kind::Nexus,
        _ => Kind::Custom,
    }
}

/// A format-1 Nexus mod is known by its mod id, since the folder it installs into can change.
fn v1_id(m: &ModV1, kind: Kind) -> String {
    match m.mod_id {
        Some(id) if kind == Kind::Nexus => id.to_string(),
        _ => m.name.clone(),
    }
}

/// A definition of either format, as the pages and [`diff`] read it.
#[derive(Debug)]
pub struct View {
    pub ordered: bool,
    pub environment: BTreeMap<String, String>,
    pub sources: Vec<Source>,
    pub mods: Vec<Entry>,
    pub config: Vec<ConfigFile>,
}

#[derive(Debug)]
pub struct Entry {
    pub key: String,
    pub kind: Kind,
    /// The kind's name, or the id of one of the definition's sources.
    pub source: String,
    pub id: String,
    pub file: Option<String>,
    pub version: String,
    pub enabled: bool,
    pub name: Option<String>,
    pub url: Option<String>,
}

impl Entry {
    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }
}

pub fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn is_modpack_name(s: &str) -> bool {
    s.len() <= 64 && is_name(s)
}

fn is_package_name(s: &str) -> bool {
    s.rsplit_once('-').is_some_and(|(owner, name)| is_name(owner) && is_name(name))
}

fn is_number(s: &str) -> bool {
    (1..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_base62(s: &str) -> bool {
    (1..=16).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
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

/// An https link whose host is exactly one of `sites`.
fn link_ok(url: &str, sites: &[&str]) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    url.len() <= 500
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
        && sites.iter().any(|s| host.eq_ignore_ascii_case(s))
}

fn config_path_ok(path: &str, dirs: &[String]) -> bool {
    let Some(rest) = dirs.iter().find_map(|d| path.strip_prefix(d.as_str())) else { return false };
    let extension_ok =
        rest.rsplit_once('.').is_some_and(|(_, ext)| CONFIG_EXTENSIONS.iter().any(|x| ext.eq_ignore_ascii_case(x)));
    path.len() <= 260
        && extension_ok
        && !path.chars().any(|c| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        && rest.split('/').all(|part| !part.is_empty() && part != "." && part != ".." && !part.ends_with([' ', '.']))
}

/// Reads and checks a definition before it is stored. Strata checks the same before it applies one, with the cases
/// in `tests/fixtures/modpack-definitions.json`.
pub fn validate(value: Value, community: &str, rules: &PackRules, own_origin: &str) -> Result<Definition, String> {
    let format = Definition::format_of(&value)?;
    if !rules.formats.contains(&format) {
        return Err(format!("{community} does not take format {format} modpacks"));
    }
    let d = Definition::read(value)?;
    let allowed = |kind: Kind, id: &str| {
        if rules.mod_kinds.contains(&kind) {
            Ok(())
        } else {
            Err(format!("{id}: {community} modpacks cannot hold {} mods", kind.as_str()))
        }
    };
    let mut keys = HashSet::new();
    let mut add = |kind: Kind, id: &str, slot: Option<&str>| {
        let key = key(kind, id, slot);
        if keys.insert(key.clone()) { Ok(()) } else { Err(format!("{key} is listed twice")) }
    };
    match &d {
        Definition::V1(v) => {
            let source_ids =
                check_common(&v.community, &v.sources, v.mods.len(), &v.config, community, rules, own_origin)?;
            for m in &v.mods {
                let kind = v1_kind(&m.source);
                if kind == Kind::Custom && !source_ids.contains(m.source.as_str()) {
                    return Err(format!("{} comes from {:?}, which the definition does not list", m.name, m.source));
                }
                allowed(kind, &m.name)?;
                check_v1_mod(m, kind)?;
                add(kind, &v1_id(m, kind), None)?;
            }
        }
        Definition::V2(v) => {
            let source_ids =
                check_common(&v.community, &v.sources, v.mods.len(), &v.config, community, rules, own_origin)?;
            if v.environment.len() > MAX_ENVIRONMENT {
                return Err(format!("the environment holds at most {MAX_ENVIRONMENT} values"));
            }
            for (name, value) in &v.environment {
                if !(1..=32).contains(&name.len()) || !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
                    return Err(format!("{name:?} is not an environment name (a-z and _, at most 32)"));
                }
                if !plain_text(value, 64) {
                    return Err(format!("the environment's {name} must be 1 to 64 characters"));
                }
            }
            for m in &v.mods {
                let kind = match Kind::named(&m.source) {
                    Some(kind) => kind,
                    None if source_ids.contains(m.source.as_str()) => Kind::Custom,
                    None => {
                        return Err(format!("{} comes from {:?}, which the definition does not list", m.id, m.source));
                    }
                };
                allowed(kind, &m.id)?;
                check_v2_mod(m, kind)?;
                add(kind, &m.id, m.slot.as_deref())?;
            }
        }
    }
    Ok(d)
}

/// The checks both formats share. Returns the ids of the definition's own sources.
fn check_common<'a>(
    d_community: &str,
    sources: &'a [Source],
    mods: usize,
    config: &[ConfigFile],
    community: &str,
    rules: &PackRules,
    own_origin: &str,
) -> Result<HashSet<&'a str>, String> {
    if d_community != community {
        return Err(format!("the definition is for {d_community:?}, not {community:?}"));
    }
    let mut source_ids = HashSet::new();
    for s in sources {
        let id_ok = !s.id.is_empty()
            && s.id.len() <= 64
            && s.id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !id_ok || RESERVED_SOURCES.contains(&s.id.as_str()) {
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
    if mods > MAX_MODS {
        return Err(format!("a modpack holds at most {MAX_MODS} mods"));
    }
    if config.len() > MAX_FILES {
        return Err(format!("a modpack holds at most {MAX_FILES} config files"));
    }
    let mut paths = HashSet::new();
    let mut total = 0;
    for f in config {
        if !config_path_ok(&f.path, &rules.config_dirs) {
            return Err(format!(
                "{:?} is not a config file path (under {}, with `/`, ending in .{})",
                f.path,
                rules.config_dirs.join(" or "),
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
    Ok(source_ids)
}

fn check_v1_mod(m: &ModV1, kind: Kind) -> Result<(), String> {
    if kind == Kind::Nexus {
        if m.mod_id.is_none() || m.file_id.is_none() {
            return Err(format!("the nexus mod {} needs its mod_id and file_id", m.name));
        }
        if !plain_text(&m.name, 128) || m.name.contains(['/', '\\']) {
            return Err(format!("{:?} is not a usable folder name", m.name));
        }
    } else {
        if m.mod_id.is_some() || m.file_id.is_some() {
            return Err(format!("{}: mod_id and file_id are for nexus mods only", m.name));
        }
        if !is_package_name(&m.name) {
            return Err(format!("{:?} is not an Owner-Name package name", m.name));
        }
    }
    if !plain_text(&m.version, 32) {
        return Err(format!("{}: the version must be 1 to 32 characters", m.name));
    }
    if m.display_name.as_deref().is_some_and(|n| !plain_text(n, 128)) {
        return Err(format!("{}: the display name must be 1 to 128 characters", m.name));
    }
    Ok(())
}

fn check_v2_mod(m: &ModV2, kind: Kind) -> Result<(), String> {
    let id = &m.id;
    if !kind.id_ok(id) {
        return Err(if kind.is_package() {
            format!("{id:?} is not an Owner-Name package name")
        } else {
            format!("{id:?} is not a valid {} id", kind.as_str())
        });
    }
    match (&m.file, kind.takes_file()) {
        (None, true) => return Err(format!("{id}: a {} mod needs its file id", kind.as_str())),
        (Some(_), false) => return Err(format!("{id}: {} mods take no file", kind.as_str())),
        (Some(file), true) if !kind.file_ok(file) => {
            return Err(format!("{file:?} is not a valid {} file id", kind.as_str()));
        }
        _ => {}
    }
    if !plain_text(&m.version, 128) {
        return Err(format!("{id}: the version must be 1 to 128 characters"));
    }
    if m.name.as_deref().is_some_and(|n| !plain_text(n, 128)) {
        return Err(format!("{id}: the name must be 1 to 128 characters"));
    }
    if m.slot.as_deref().is_some_and(|s| !(1..=32).contains(&s.len()) || !s.bytes().all(|b| b.is_ascii_lowercase())) {
        return Err(format!("{id}: the slot is 1 to 32 letters a-z"));
    }
    if let Some(url) = &m.url {
        if kind.sites().is_empty() {
            return Err(format!("{id}: {} mods take no url", kind.as_str()));
        }
        if !link_ok(url, kind.sites()) {
            return Err(format!("{url:?} is not an https link to {}", kind.sites().join(" or ")));
        }
    }
    Ok(())
}

/// What changed from one revision to the next.
#[derive(Debug, Default)]
pub struct Diff<'a> {
    pub added: Vec<&'a Entry>,
    pub removed: Vec<&'a Entry>,
    pub updated: Vec<(&'a Entry, &'a Entry)>,
    pub switched_on: Vec<&'a Entry>,
    pub switched_off: Vec<&'a Entry>,
    /// Both revisions are ordered, and the mods both hold are in a different order.
    pub reordered: bool,
    /// Environment values that changed: (name, old, new).
    pub environment: Vec<(&'a str, Option<&'a str>, Option<&'a str>)>,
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
            && !self.reordered
            && self.environment.is_empty()
            && self.files_added.is_empty()
            && self.files_removed.is_empty()
            && self.files_changed.is_empty()
    }
}

pub fn diff<'a>(old: &'a View, new: &'a View) -> Diff<'a> {
    let mut d = Diff::default();
    for m in &new.mods {
        match old.mods.iter().find(|o| o.key == m.key) {
            None => d.added.push(m),
            Some(o) if o.version != m.version || o.file != m.file => d.updated.push((o, m)),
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
    d.removed = old.mods.iter().filter(|o| !new.mods.iter().any(|m| m.key == o.key)).collect();
    if old.ordered && new.ordered {
        let (in_old, in_new): (HashSet<&str>, HashSet<&str>) =
            (old.mods.iter().map(|m| m.key.as_str()).collect(), new.mods.iter().map(|m| m.key.as_str()).collect());
        let shared = |mods: &'a [Entry], other: &HashSet<&str>| -> Vec<&'a str> {
            mods.iter().map(|m| m.key.as_str()).filter(|k| other.contains(k)).collect()
        };
        d.reordered = shared(&old.mods, &in_new) != shared(&new.mods, &in_old);
    }
    let names: std::collections::BTreeSet<&str> =
        old.environment.keys().chain(new.environment.keys()).map(String::as_str).collect();
    for name in names {
        let (o, n) = (old.environment.get(name).map(String::as_str), new.environment.get(name).map(String::as_str));
        if o != n {
            d.environment.push((name, o, n));
        }
    }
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

/// Removes stored settings files and icons no revision or modpack names. A push uploads its files before it names
/// them, so only files older than `min_age` go. A stored definition that is not JSON stops the cleanup, since the
/// files it names are unknown.
pub fn remove_unused_blobs(state: &AppState, min_age: Duration) -> Result<usize, String> {
    let mut used: HashSet<String> = state.db.modpack_icons().map_err(|e| e.to_string())?.into_iter().collect();
    for json in state.db.all_definitions().map_err(|e| e.to_string())? {
        let d: Value = serde_json::from_str(&json).map_err(|e| format!("a stored definition: {e}"))?;
        let files = d.get("config").and_then(Value::as_array).into_iter().flatten();
        used.extend(files.filter_map(|f| f.get("sha256")?.as_str().map(str::to_string)));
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
        .route(&format!("{pack}/readme"), put(set_readme))
        .route(&format!("{pack}/icon"), put(set_icon))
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
    icon_url: Option<String>,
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
        icon_url: (!p.icon.is_empty()).then(|| urls.blob(&p.icon)),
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
    definition: Value,
    #[serde(default)]
    changelog: String,
    description: Option<String>,
    readme: Option<String>,
    icon: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadmeBody {
    readme: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IconBody {
    icon: String,
}

fn json_status(status: StatusCode, body: serde_json::Value) -> Response {
    (status, Json(body)).into_response()
}

fn checked_readme<'a>(readme: &'a str, rules: &PackRules) -> Result<&'a str, ApiError> {
    let readme = readme.trim();
    if readme.chars().count() > rules.max_readme {
        return Err(ApiError::bad_request(format!("the README is at most {} characters", rules.max_readme)));
    }
    Ok(readme)
}

/// `PUT …/readme`: replaces the README without a revision, so subscribers have nothing to update.
async fn set_readme(
    State(state): State<Arc<AppState>>,
    Path((c, owner, name)): Path<(String, String, String)>,
    headers: HeaderMap,
    body: Result<Json<ReadmeBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let uploader = authenticate(&state, &headers, true)?;
    let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
    if !uploader.may_publish(&owner) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, uploader.refusal(&owner)));
    }
    let pack = find_modpack(&state, &c, &owner, &name)?;
    let readme = checked_readme(&body.readme, &find_community(&state.index(), &c)?.modpacks)?;
    state.db.set_modpack_readme(pack.id, readme).map_err(ApiError::internal)?;
    tracing::info!(uploader = %uploader.label(), community = %c, "replaced the README of modpack {owner}/{name}");
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Why `bytes` cannot be a modpack's icon, if it cannot.
fn icon_problem(bytes: &[u8], rules: &PackRules) -> Option<String> {
    if bytes.len() > rules.max_icon {
        return Some(format!("the icon is at most {} KiB", rules.max_icon >> 10));
    }
    let Some(image) = images::sniff(bytes) else { return Some("the icon is not a PNG, JPEG or WebP image".into()) };
    (image.width > MAX_ICON_SIDE || image.height > MAX_ICON_SIDE)
        .then(|| format!("the icon is {}x{} pixels; it is at most {MAX_ICON_SIDE} a side", image.width, image.height))
}

/// Checks the icon a push or `PUT …/icon` names: false when the server does not have it yet, so the client uploads
/// it first.
async fn icon_stored(config: &Config, sha: &str, rules: &PackRules) -> Result<bool, ApiError> {
    if !is_sha256(sha) {
        return Err(ApiError::bad_request("the icon is named by its sha256: 64 lowercase hex digits"));
    }
    match tokio::fs::read(blob_path(config, sha)).await {
        Ok(bytes) => icon_problem(&bytes, rules).map_or(Ok(true), |e| Err(ApiError::bad_request(e))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(ApiError::internal(e)),
    }
}

fn upload_first(what: &str, missing: &[&str]) -> Response {
    json_status(StatusCode::UNPROCESSABLE_ENTITY, json!({"error": format!("upload {what} first"), "missing": missing}))
}

/// `PUT …/icon`: sets the icon to an uploaded image, or removes it when empty, without a revision.
async fn set_icon(
    State(state): State<Arc<AppState>>,
    Path((c, owner, name)): Path<(String, String, String)>,
    headers: HeaderMap,
    body: Result<Json<IconBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let uploader = authenticate(&state, &headers, true)?;
    let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
    if !uploader.may_publish(&owner) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, uploader.refusal(&owner)));
    }
    let pack = find_modpack(&state, &c, &owner, &name)?;
    let rules = find_community(&state.index(), &c)?.modpacks.clone();
    let icon = body.icon.trim();
    if !icon.is_empty() && !icon_stored(&state.config, icon, &rules).await? {
        return Ok(upload_first("the icon", &[icon]));
    }
    state.db.set_modpack_icon(pack.id, icon).map_err(ApiError::internal)?;
    tracing::info!(uploader = %uploader.label(), community = %c, "replaced the icon of modpack {owner}/{name}");
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST …/revisions`: stores the next revision, or creates the modpack with revision 1 when `base_revision` is null.
/// Answers 422 with the config files and icon the server lacks (upload them to `/api/v2/blobs/{sha256}`, then push again),
/// and 409 with the latest revision when someone pushed since `base_revision`.
async fn push(
    State(state): State<Arc<AppState>>,
    Path((c, owner, name)): Path<(String, String, String)>,
    headers: HeaderMap,
    body: Result<Json<PushBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let uploader = authenticate(&state, &headers, true)?;
    let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let rules = find_community(&state.index(), &c)?.modpacks.clone();
    if !is_team_name(&owner) || !is_modpack_name(&name) {
        return Err(ApiError::bad_request("owner and name use letters, digits and _ (at most 64)"));
    }
    if !uploader.may_publish(&owner) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, uploader.refusal(&owner)));
    }
    let definition = validate(body.definition, &c, &rules, state.urls.origin()).map_err(ApiError::bad_request)?;
    let description = body.description.as_deref().map(str::trim);
    if description.is_some_and(|d| d.chars().count() > MAX_DESCRIPTION || d.chars().any(|c| c.is_control())) {
        return Err(ApiError::bad_request(format!(
            "the description is one line of at most {MAX_DESCRIPTION} characters"
        )));
    }
    if body.changelog.chars().count() > MAX_CHANGELOG {
        return Err(ApiError::bad_request(format!("the changelog is at most {MAX_CHANGELOG} characters")));
    }
    let readme = body.readme.as_deref().map(|r| checked_readme(r, &rules)).transpose()?;
    let icon = body.icon.as_deref().map(str::trim);

    let mut missing: Vec<&str> = definition
        .config()
        .iter()
        .map(|f| f.sha256.as_str())
        .filter(|sha| !blob_path(&state.config, sha).is_file())
        .collect();
    if let Some(sha) = icon.filter(|i| !i.is_empty())
        && !icon_stored(&state.config, sha, &rules).await?
    {
        missing.push(sha);
    }
    missing.sort_unstable();
    missing.dedup();
    if !missing.is_empty() {
        return Ok(upload_first("these files", &missing));
    }

    let definition = definition.to_json();
    let created_by = uploader.label();
    let pushed = state.db.push_revision(&NewRevision {
        community: &c,
        owner: &owner,
        name: &name,
        base: body.base_revision,
        definition: &definition,
        changelog: body.changelog.trim(),
        description,
        readme,
        icon,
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
                (header::CONTENT_TYPE, images::sniff(&bytes).map_or("application/octet-stream", |i| i.mime)),
                (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(ApiError::not_found("no such file")),
        Err(e) => Err(ApiError::internal(e)),
    }
}

/// `PUT /api/v2/blobs/{sha256}`: stores a config file or icon a push is going to name. The name must be the body's sha256.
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

    pub fn listed_mod(name: &str, version: &str) -> Value {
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
        let v1 = definition(json!([listed_mod("Team-Old", "1.0.0")]), json!([]));
        let first = push(&s, None, v1.clone()).await;
        assert_eq!(first.status, StatusCode::CREATED, "{}", first.text());
        assert_eq!(first.json()["revision"], 1);
        assert_eq!(first.json()["page_url"], "http://modhost.test/c/valheim/modpacks/Team/Pack/");

        let again = push(&s, None, v1.clone()).await;
        assert_eq!((again.status, again.json()["latest"].clone()), (StatusCode::CONFLICT, json!(1)));
        let v2 = definition(json!([listed_mod("Team-Old", "1.0.0"), listed_mod("Other-Mod", "2.0.0")]), json!([]));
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
        assert_eq!(r1["definition"], definition(json!([listed_mod("Team-Old", "1.0.0")]), json!([])));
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
            (json!({"format": 3, "community": "valheim", "mods": []}), "format 3"),
            (json!({"format": 1, "community": "other", "mods": []}), "not \"valheim\""),
            (json!({"format": 1, "community": "valheim", "mods": [], "extra": 1}), "unknown field"),
            (
                definition(json!([{"source": "mine", "name": "A-B", "version": "1", "enabled": true}]), json!([])),
                "does not list",
            ),
            (definition(json!([listed_mod("NoOwner", "1.0.0")]), json!([])), "Owner-Name"),
            (definition(json!([listed_mod("A-B", "1.0.0"), listed_mod("a-b", "2.0.0")]), json!([])), "listed twice"),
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

    async fn put_readme(s: &TestServer, uri: &str, token: Option<&str>, body: Value) -> TestResponse {
        let mut req = Request::put(format!("{uri}/readme")).header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        s.send(req.body(Body::from(body.to_string())).unwrap()).await
    }

    #[tokio::test]
    async fn authors_replace_the_readme_without_a_revision() {
        let s = server().await;
        let readme = |text: &str| json!({"readme": text});
        let early = put_readme(&s, PACK, Some(TOKEN), readme("# New")).await;
        assert_eq!(early.status, StatusCode::NOT_FOUND, "{}", early.text());
        assert_eq!(push(&s, None, definition(json!([]), json!([]))).await.status, StatusCode::CREATED);

        assert_eq!(put_readme(&s, PACK, None, readme("# New")).await.status, StatusCode::UNAUTHORIZED);
        let elsewhere = "/api/v2/communities/valheim/modpacks/Else/Pack";
        assert_eq!(put_readme(&s, elsewhere, Some(TOKEN), readme("# New")).await.status, StatusCode::FORBIDDEN);
        let long = put_readme(&s, PACK, Some(TOKEN), readme(&"a".repeat(100_001))).await;
        assert_eq!(long.status, StatusCode::BAD_REQUEST, "{}", long.text());
        let extra = put_readme(&s, PACK, Some(TOKEN), json!({"readme": "x", "extra": 1})).await;
        assert_eq!(extra.status, StatusCode::BAD_REQUEST);

        let ok = put_readme(&s, PACK, Some(TOKEN), readme("  # New\n\nText\n")).await;
        assert_eq!(ok.status, StatusCode::NO_CONTENT, "{}", ok.text());
        let pack = s.state.db.modpack("valheim", "Team", "Pack").unwrap().unwrap();
        assert_eq!(s.state.db.modpack_readme(pack.id).unwrap(), "# New\n\nText");
        assert_eq!(pack.latest, 1, "subscribers have no revision to fetch");
    }

    async fn put_icon(s: &TestServer, token: Option<&str>, icon: &str) -> TestResponse {
        let mut req = Request::put(format!("{PACK}/icon")).header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        s.send(req.body(Body::from(json!({"icon": icon}).to_string())).unwrap()).await
    }

    #[tokio::test]
    async fn icons_are_uploaded_then_named_by_a_push_or_put() {
        let s = server().await;
        let icon = png(256, 256);
        let sha = sha256_hex(&icon);
        let body = |base: Option<i64>, icon: &str| json!({"base_revision": base, "definition": definition(json!([]), json!([])), "icon": icon});
        let first = push_as(&s, PACK, TOKEN, body(None, &sha)).await;
        assert_eq!(first.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", first.text());
        assert_eq!(first.json()["missing"], json!([sha]));
        assert_eq!(push_as(&s, PACK, TOKEN, body(None, "ABC")).await.status, StatusCode::BAD_REQUEST);
        assert_eq!(put_blob(&s, TOKEN, &sha, icon.clone()).await.status, StatusCode::CREATED);
        assert_eq!(push_as(&s, PACK, TOKEN, body(None, &sha)).await.status, StatusCode::CREATED);

        let url = format!("http://modhost.test/api/v2/blobs/{sha}");
        assert_eq!(s.get(PACK).await.json()["icon_url"], url);
        assert_eq!(s.get("/api/v2/communities/valheim/modpacks").await.json()["modpacks"][0]["icon_url"], url);
        let served = s.get(&format!("/api/v2/blobs/{sha}")).await;
        assert_eq!((served.status, served.body.to_vec()), (StatusCode::OK, icon));
        assert_eq!(served.headers["content-type"], "image/png");
        assert_eq!(served.headers["x-content-type-options"], "nosniff");
        assert_eq!(push(&s, Some(1), definition(json!([]), json!([]))).await.status, StatusCode::CREATED);
        assert_eq!(s.get(PACK).await.json()["icon_url"], url, "a push without one keeps it");

        let other = png(64, 32);
        let other_sha = sha256_hex(&other);
        assert_eq!(put_icon(&s, None, &other_sha).await.status, StatusCode::UNAUTHORIZED);
        let early = put_icon(&s, Some(TOKEN), &other_sha).await;
        assert_eq!(
            (early.status, early.json()["missing"].clone()),
            (StatusCode::UNPROCESSABLE_ENTITY, json!([other_sha]))
        );
        put_blob(&s, TOKEN, &other_sha, other).await;
        assert_eq!(put_icon(&s, Some(TOKEN), &other_sha).await.status, StatusCode::NO_CONTENT);
        let pack = s.state.db.modpack("valheim", "Team", "Pack").unwrap().unwrap();
        assert_eq!((pack.icon.as_str(), pack.latest), (other_sha.as_str(), 2), "changed without a revision");

        assert_eq!(put_icon(&s, Some(TOKEN), "").await.status, StatusCode::NO_CONTENT);
        assert_eq!(s.get(PACK).await.json()["icon_url"], Value::Null, "an empty one removes it");
    }

    #[tokio::test]
    async fn icons_are_small_raster_images() {
        let s = server().await;
        assert_eq!(push(&s, None, definition(json!([]), json!([]))).await.status, StatusCode::CREATED);
        let mut heavy = png(256, 256);
        heavy.resize(MAX_ICON + 1, 0);
        for (bytes, error) in [
            (b"<svg xmlns='http://www.w3.org/2000/svg'/>".to_vec(), "not a PNG, JPEG or WebP"),
            (png(2048, 256), "2048x256 pixels"),
            (heavy, "at most 512 KiB"),
        ] {
            let sha = sha256_hex(&bytes);
            put_blob(&s, TOKEN, &sha, bytes).await;
            let r = put_icon(&s, Some(TOKEN), &sha).await;
            assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
            assert!(r.json()["error"].as_str().unwrap().contains(error), "{}", r.text());
        }
        let svg = s.get(&format!("/api/v2/blobs/{}", sha256_hex(b"<svg xmlns='http://www.w3.org/2000/svg'/>"))).await;
        assert_eq!(svg.headers["content-type"], "application/octet-stream", "only raster images are served as images");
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
        let icon = png(64, 64);
        put_blob(&s, TOKEN, &sha256_hex(&icon), icon.clone()).await;
        assert_eq!(put_icon(&s, Some(TOKEN), &sha256_hex(&icon)).await.status, StatusCode::NO_CONTENT);
        assert_eq!(remove_unused_blobs(&s.state, Duration::ZERO).unwrap(), 0, "the icon is in use");
        s.state.db.delete_modpack(pack.id).unwrap();
        assert_eq!(remove_unused_blobs(&s.state, Duration::ZERO).unwrap(), 3);
    }

    #[tokio::test]
    async fn cleanup_reads_both_formats_and_stops_on_a_damaged_row() {
        let s = server().await;
        let (one, two, unused) = (b"one".to_vec(), b"two".to_vec(), b"unused".to_vec());
        for bytes in [&one, &two, &unused] {
            put_blob(&s, TOKEN, &sha256_hex(bytes), bytes.clone()).await;
        }
        push(&s, None, definition(json!([]), json!([file("BepInEx/config/a.cfg", &one)]))).await;
        let v2 =
            json!({"format": 2, "community": "valheim", "mods": [], "config": [file("BepInEx/config/b.cfg", &two)]});
        assert_eq!(push(&s, Some(1), v2).await.status, StatusCode::CREATED);

        let damaged = NewRevision {
            community: "valheim",
            owner: "Team",
            name: "Broken",
            base: None,
            definition: "{not json",
            changelog: "",
            description: None,
            readme: None,
            icon: None,
            created_by: "test",
        };
        s.state.db.push_revision(&damaged).unwrap();
        assert!(remove_unused_blobs(&s.state, Duration::ZERO).unwrap_err().contains("a stored definition"));
        assert!(blob_path(&s.state.config, &sha256_hex(&unused)).exists(), "nothing goes while a row is unreadable");

        let broken = s.state.db.modpack("valheim", "Team", "Broken").unwrap().unwrap();
        s.state.db.delete_modpack(broken.id).unwrap();
        assert_eq!(remove_unused_blobs(&s.state, Duration::ZERO).unwrap(), 1);
        for kept in [&one, &two] {
            assert!(blob_path(&s.state.config, &sha256_hex(kept)).exists(), "named by a format-1 and a format-2 row");
        }
    }

    #[test]
    fn diffs_name_what_changed() {
        let def = |v: Value| Definition::read(v).unwrap().view();
        let nexus = |file: u64| json!({"source": "nexus", "name": "Ui", "version": "1", "mod_id": 5, "file_id": file, "enabled": true});
        let off = json!({"source": "thunderstore", "name": "A-Off", "version": "1", "enabled": false});
        let old = def(definition(
            json!([
                listed_mod("A-Same", "1"),
                listed_mod("A-Gone", "1"),
                listed_mod("A-Up", "1"),
                listed_mod("A-Off", "1"),
                nexus(1)
            ]),
            json!([
                file("BepInEx/config/same.cfg", b"1"),
                file("BepInEx/config/gone.cfg", b"1"),
                file("BepInEx/config/edit.cfg", b"1")
            ]),
        ));
        let new = def(definition(
            json!([listed_mod("A-Same", "1"), listed_mod("A-Up", "2"), off, listed_mod("A-New", "1"), nexus(2)]),
            json!([
                file("BepInEx/config/same.cfg", b"1"),
                file("BepInEx/config/edit.cfg", b"2"),
                file("BepInEx/config/new.cfg", b"1")
            ]),
        ));
        let d = diff(&old, &new);
        let names = |v: &[&Entry]| v.iter().map(|m| m.label().to_string()).collect::<Vec<_>>();
        assert_eq!(names(&d.added), ["A-New"]);
        assert_eq!(names(&d.removed), ["A-Gone"]);
        assert_eq!(
            d.updated.iter().map(|(o, n)| (o.version.as_str(), n.label())).collect::<Vec<_>>(),
            [("1", "A-Up"), ("1", "Ui")]
        );
        assert!(!d.reordered, "format 1 has no order");
        assert_eq!(names(&d.switched_off), ["A-Off"]);
        assert!(d.switched_on.is_empty());
        assert_eq!(
            (d.files_added, d.files_removed, d.files_changed),
            (vec!["BepInEx/config/new.cfg"], vec!["BepInEx/config/gone.cfg"], vec!["BepInEx/config/edit.cfg"])
        );
        assert!(diff(&new, &new).is_empty());
    }

    #[test]
    fn the_same_pack_in_either_format_has_no_changes() {
        let v1 = json!({"format": 1, "community": "valheim", "mods": [
            listed_mod("A-B", "1.0.0"),
            {"source": "nexus", "name": "Ui", "display_name": "Better UI", "version": "2.1", "mod_id": 189, "file_id": 4511, "enabled": false}
        ], "config": [file("BepInEx/config/a.cfg", b"a")]});
        let v2 = json!({"format": 2, "community": "valheim", "mods": [
            {"source": "thunderstore", "id": "A-B", "version": "1.0.0", "enabled": true},
            {"source": "nexus", "id": "189", "file": "4511", "name": "Better UI", "version": "2.1", "enabled": false}
        ], "config": [file("BepInEx/config/a.cfg", b"a")]});
        let (old, new) = (Definition::read(v1).unwrap().view(), Definition::read(v2).unwrap().view());
        assert_eq!(old.mods.iter().map(|m| m.key.as_str()).collect::<Vec<_>>(), ["a-b", "nexus:189"]);
        assert!(diff(&old, &new).is_empty(), "{:?}", diff(&old, &new));
        assert!(diff(&new, &old).is_empty());
    }

    #[test]
    fn order_and_environment_changes_are_named() {
        let pack = |ids: &[&str], ordered: bool, edition: &str| {
            let mods: Vec<Value> =
                ids.iter().map(|id| json!({"source": "workshop", "id": id, "version": "1", "enabled": true})).collect();
            let d = json!({"format": 2, "community": "conan-exiles", "ordered": ordered,
                "environment": {"edition": edition}, "mods": mods});
            Definition::read(d).unwrap().view()
        };
        let old = pack(&["1", "2", "3"], true, "legacy");
        let added_only = pack(&["1", "9", "2", "3"], true, "legacy");
        assert!(diff(&old, &added_only).added.len() == 1 && !diff(&old, &added_only).reordered);
        let removed_and_moved = pack(&["3", "1"], true, "legacy");
        assert!(diff(&old, &removed_and_moved).reordered);
        assert!(!diff(&old, &pack(&["3", "1", "2"], false, "legacy")).reordered, "only when both are ordered");
        let enhanced = pack(&["1", "2", "3"], true, "enhanced");
        let edition = diff(&old, &enhanced);
        assert_eq!(edition.environment, [("edition", Some("legacy"), Some("enhanced"))]);
        assert!(!edition.is_empty());
    }

    /// The cases Strata runs too: every definition through `validate`, and the keys of the valid ones.
    #[test]
    fn shared_definition_cases() {
        #[derive(Deserialize)]
        struct Cases {
            communities: BTreeMap<String, PackRules>,
            cases: Vec<Case>,
        }
        #[derive(Deserialize)]
        struct Case {
            name: String,
            community: String,
            definition: Value,
            valid: bool,
            error: Option<String>,
            keys: Option<Vec<String>>,
        }
        let file: Cases = serde_json::from_str(include_str!("../tests/fixtures/modpack-definitions.json"))
            .expect("the case file reads");
        for case in file.cases {
            let rules = &file.communities[&case.community];
            match validate(case.definition, &case.community, rules, "https://modhost.test") {
                Ok(d) => {
                    assert!(case.valid, "{}: accepted", case.name);
                    let keys: Vec<String> = d.view().mods.into_iter().map(|m| m.key).collect();
                    assert_eq!(Some(keys), case.keys, "{}", case.name);
                }
                Err(e) => {
                    assert!(!case.valid, "{}: {e}", case.name);
                    let wanted = case.error.unwrap_or_default();
                    assert!(e.contains(&wanted), "{}: {e:?} does not say {wanted:?}", case.name);
                }
            }
        }
    }

    #[tokio::test]
    async fn format_2_goes_only_where_the_community_takes_it() {
        let s = TestServer::new(
            |c| {
                c.publishers =
                    vec![Publisher { name: "team".into(), token: TOKEN.into(), owners: vec!["Team".into()] }];
                c.communities
                    .push(crate::config::CommunityConfig { identifier: "minecraft".into(), ..Default::default() });
                c.communities.push(crate::config::CommunityConfig {
                    identifier: "quiet".into(),
                    mod_kinds: Some(vec![Kind::Workshop]),
                    strata_modpacks: Some(false),
                    ..Default::default()
                });
            },
            &[
                ("valheim/Team-Old-1.0.0.zip", package_zip("Old", "1.0.0", &[])),
                ("lethal-company/Team-Old-1.0.0.zip", package_zip("Old", "1.0.0", &[])),
            ],
        )
        .await;
        let pack = |c: &str| format!("/api/v2/communities/{c}/modpacks/Team/Pack");
        let v2 = |c: &str, mods: Value| {
            json!({"base_revision": null, "definition": {"format": 2, "community": c, "ordered": true,
                "environment": {"minecraft": "1.21.1"}, "sources": [], "mods": mods, "config": []}})
        };
        let sodium =
            json!([{"source": "modrinth", "id": "AANobbMI", "file": "tFw0iWAk", "version": "0.6.0", "enabled": true}]);
        let stored = push_as(&s, &pack("minecraft"), TOKEN, v2("minecraft", sodium.clone())).await;
        assert_eq!(stored.status, StatusCode::CREATED, "{}", stored.text());
        let r1 = s.get(&format!("{}/revisions/1", pack("minecraft"))).await.json();
        assert_eq!(r1["definition"], v2("minecraft", sodium)["definition"], "stored as sent");

        let refusals = [
            (pack("lethal-company"), v2("lethal-company", json!([])), "does not take format 2"),
            (pack("quiet"), v2("quiet", json!([])), "does not take format 2"),
            (
                pack("quiet"),
                json!({"base_revision": null, "definition": definition(json!([]), json!([]))}),
                "does not take format 1",
            ),
            (
                pack("minecraft"),
                json!({"base_revision": null, "definition": {"format": 1, "community": "minecraft", "mods": []}}),
                "does not take format 1",
            ),
            (
                pack("minecraft"),
                v2("minecraft", json!([{"source": "workshop", "id": "1", "version": "1", "enabled": true}])),
                "cannot hold workshop",
            ),
        ];
        for (uri, body, error) in refusals {
            let res = push_as(&s, &uri, TOKEN, body).await;
            assert_eq!(res.status, StatusCode::BAD_REQUEST, "{uri}: {}", res.text());
            assert!(res.json()["error"].as_str().unwrap().contains(error), "{uri}: {}", res.text());
        }
        let valheim = push_as(&s, &pack("valheim"), TOKEN, v2("valheim", json!([]))).await;
        assert_eq!(valheim.status, StatusCode::CREATED, "Valheim takes both formats: {}", valheim.text());
        assert!(!s.packages().join("minecraft").exists(), "a modpack never makes a package folder");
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
