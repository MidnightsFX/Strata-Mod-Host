//! The in-memory index of every community, rebuilt by [`Scanner`] when files change.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use flate2::Compression;
use flate2::write::GzEncoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tracing::{info, warn};
use uuid::Uuid;

use crate::config::{CommunityConfig, Config, is_community_id, strata_game};
use crate::metadata::{self, Metadata, PackageMeta};
use crate::modpacks::{DEFAULT_CONFIG_DIR, DEFAULT_KINDS, PackRules};
use crate::package::{PackageFile, read_package_file};
use crate::urls::Urls;
use crate::{art, v1};

pub struct Index {
    pub communities: Vec<Community>,
    chunks: HashMap<(String, String), Chunk>,
}

#[derive(Clone)]
pub struct Chunk {
    pub bytes: Bytes,
    pub last_modified: SystemTime,
}

pub struct Community {
    pub id: String,
    pub name: String,
    pub discord_url: Option<String>,
    pub wiki_url: Option<String>,
    pub steam_app_id: Option<u32>,
    /// Off for a community that only holds modpacks: it has no package listing, uploads or package pages.
    pub serves_packages: bool,
    pub strata_modpacks: bool,
    pub nexus_domain: Option<String>,
    pub modpacks: PackRules,
    pub categories: Vec<Category>,
    /// Listing order: pinned first, then most recently updated.
    pub packages: Vec<Package>,
    by_id: HashMap<String, usize>,
    pub problems: Vec<Problem>,
    pub v1_json: Bytes,
    pub v1_index: Bytes,
    chunk_hashes: Vec<String>,
    pub last_modified: SystemTime,
}

pub struct Category {
    pub name: String,
    pub slug: String,
    pub package_count: usize,
}

pub struct Problem {
    pub file: String,
    pub error: String,
}

pub struct Package {
    pub owner: String,
    pub name: String,
    pub full_name: String,
    pub uuid: Uuid,
    pub categories: Vec<String>,
    pub pinned: bool,
    pub deprecated: bool,
    pub nsfw: bool,
    pub donation_link: Option<String>,
    pub date_created: DateTime<Utc>,
    pub date_updated: DateTime<Utc>,
    pub total_downloads: u64,
    /// Newest first.
    pub versions: Vec<PackageVersion>,
}

pub struct PackageVersion {
    pub file: Arc<PackageFile>,
    pub full_name: String,
    pub uuid: Uuid,
    pub downloads: u64,
    pub date_created: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    #[default]
    Updated,
    Created,
    Name,
    Downloads,
}

impl Sort {
    pub const ALL: [Sort; 4] = [Sort::Updated, Sort::Created, Sort::Name, Sort::Downloads];

    pub fn as_str(self) -> &'static str {
        match self {
            Sort::Updated => "updated",
            Sort::Created => "created",
            Sort::Name => "name",
            Sort::Downloads => "downloads",
        }
    }

    pub fn parse(s: &str) -> Option<Sort> {
        Sort::ALL.into_iter().find(|v| v.as_str() == s)
    }
}

pub struct Search<'a> {
    pub q: &'a str,
    /// A category slug.
    pub category: Option<&'a str>,
    pub sort: Sort,
    /// 1-based.
    pub page: usize,
    pub per_page: usize,
}

impl Index {
    pub fn empty() -> Index {
        Index { communities: Vec::new(), chunks: HashMap::new() }
    }

    pub fn community(&self, id: &str) -> Option<&Community> {
        self.communities.iter().find(|c| c.id == id)
    }

    pub fn chunk(&self, community: &str, hash: &str) -> Option<&Chunk> {
        self.chunks.get(&(community.to_string(), hash.to_string()))
    }
}

impl Community {
    pub fn package(&self, owner: &str, name: &str) -> Option<&Package> {
        self.by_id.get(&format!("{owner}-{name}")).map(|&i| &self.packages[i])
    }

    /// Returns the total number of matches and the requested page of them.
    pub fn search(&self, s: &Search) -> (usize, Vec<&Package>) {
        let q = s.q.trim().to_lowercase();
        let category = match s.category {
            Some(slug) => match self.categories.iter().find(|c| c.slug == slug) {
                Some(c) => Some(c),
                None => return (0, Vec::new()),
            },
            None => None,
        };
        let mut hits: Vec<&Package> = self
            .packages
            .iter()
            .filter(|p| category.is_none_or(|c| p.categories.contains(&c.name)))
            .filter(|p| q.is_empty() || p.matches(&q))
            .collect();
        match s.sort {
            Sort::Updated => {}
            Sort::Created => hits.sort_by_key(|p| Reverse(p.date_created)),
            Sort::Name => hits.sort_by_cached_key(|p| p.name.to_lowercase()),
            Sort::Downloads => hits.sort_by_key(|p| Reverse(p.total_downloads)),
        }
        let total = hits.len();
        let start = (s.page.max(1) - 1).saturating_mul(s.per_page);
        (total, hits.into_iter().skip(start).take(s.per_page).collect())
    }
}

impl Package {
    pub fn latest(&self) -> &PackageVersion {
        &self.versions[0]
    }

    pub fn version(&self, version_number: &str) -> Option<&PackageVersion> {
        self.versions.iter().find(|v| v.file.manifest().version_number == version_number)
    }

    fn matches(&self, q_lower: &str) -> bool {
        self.full_name.to_lowercase().contains(q_lower)
            || self.latest().file.manifest().description.to_lowercase().contains(q_lower)
    }
}

pub fn v1_date(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%S%.6f+00:00").to_string()
}

pub fn api_date(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
}

pub fn download_key(community: &str, full_name: &str) -> String {
    format!("{community}/{full_name}")
}

/// Category slugs the way Django's `slugify` makes them, so they match the slugs mod managers already know.
pub fn slugify(name: &str) -> String {
    let mut slug = String::new();
    let mut pending_dash = false;
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() || c == '_' {
            if pending_dash && !slug.is_empty() {
                slug.push('-');
            }
            pending_dash = false;
            slug.push(c);
        } else if c == '-' || c.is_whitespace() {
            pending_dash = true;
        }
    }
    if slug.is_empty() {
        slug = format!("category-{}", &sha256_hex(name.as_bytes())[..8]);
    }
    slug
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Listing {
    id: String,
    packages: bool,
    zips: Vec<Stamp>,
    metadata: Option<Stamp>,
}

/// What an index was built from; a scan that finds the same again builds nothing.
#[derive(PartialEq)]
struct Fingerprint {
    listings: Vec<Listing>,
    ignored: Vec<String>,
    downloads_generation: u64,
    likes: HashMap<String, u64>,
}

pub struct Scanner {
    config: Arc<Config>,
    urls: Urls,
    zips: HashMap<PathBuf, (Stamp, Result<Arc<PackageFile>, String>)>,
    metadata: HashMap<PathBuf, (Stamp, Result<Metadata, String>)>,
    fingerprint: Option<Fingerprint>,
    previous: Option<Arc<Index>>,
}

impl Scanner {
    pub fn new(config: Arc<Config>, urls: Urls) -> Scanner {
        Scanner { config, urls, zips: HashMap::new(), metadata: HashMap::new(), fingerprint: None, previous: None }
    }

    /// Returns a new index when a package zip, a `packages.yaml`, a download count or a like count changed.
    /// Zips are only re-read when their size or modification time changed. `likes` is keyed like `downloads`.
    pub fn scan(
        &mut self,
        downloads: &HashMap<String, u64>,
        downloads_generation: u64,
        likes: HashMap<String, u64>,
    ) -> Option<Arc<Index>> {
        let (listings, ignored) = self.list();
        let fingerprint = Fingerprint { listings, ignored, downloads_generation, likes };
        if self.fingerprint.as_ref() == Some(&fingerprint) {
            return None;
        }
        for folder in &fingerprint.ignored {
            warn!(folder = %folder, "ignored: community folder names may only use a-z, 0-9 and -");
        }
        let index = Arc::new(self.build(&fingerprint.listings, downloads, &fingerprint.likes));
        self.fingerprint = Some(fingerprint);
        self.previous = Some(index.clone());
        Some(index)
    }

    fn list(&self) -> (Vec<Listing>, Vec<String>) {
        let mut ids: Vec<String> = self.config.communities.iter().map(|c| c.identifier.clone()).collect();
        let mut folders = Vec::new();
        let mut ignored = Vec::new();
        for entry in fs::read_dir(&self.config.packages_dir).into_iter().flatten().flatten() {
            let Ok(name) = entry.file_name().into_string() else { continue };
            if !entry.file_type().is_ok_and(|t| t.is_dir()) || name.starts_with('.') || ids.contains(&name) {
                continue;
            }
            if is_community_id(&name) {
                folders.push(name);
            } else {
                ignored.push(name);
            }
        }
        folders.sort();
        ignored.sort();
        ids.extend(folders);
        let listings = ids
            .into_iter()
            .map(|id| {
                let dir = self.config.packages_dir.join(&id);
                let packages = self.config.community(&id).and_then(|c| c.packages).unwrap_or_else(|| dir.is_dir());
                if packages {
                    Listing { zips: zip_stamps(&dir), metadata: stamp(&dir.join(metadata::FILE_NAME)), packages, id }
                } else {
                    Listing { zips: Vec::new(), metadata: None, packages, id }
                }
            })
            .collect();
        (listings, ignored)
    }

    fn build(&mut self, listings: &[Listing], downloads: &HashMap<String, u64>, likes: &HashMap<String, u64>) -> Index {
        let mut chunks = HashMap::new();
        let mut communities = Vec::new();
        let mut live = HashSet::new();
        for listing in listings {
            communities.push(self.build_community(listing, downloads, likes, &mut chunks, &mut live));
        }
        self.zips.retain(|path, _| live.contains(path));
        self.metadata.retain(|path, _| live.contains(path));

        // A client may have read the previous index just before this rebuild, so its chunks stay reachable.
        if let Some(previous) = &self.previous {
            for c in &previous.communities {
                for hash in &c.chunk_hashes {
                    let key = (c.id.clone(), hash.clone());
                    if let (false, Some(chunk)) = (chunks.contains_key(&key), previous.chunks.get(&key)) {
                        chunks.insert(key, chunk.clone());
                    }
                }
            }
        }

        let packages: usize = communities.iter().map(|c| c.packages.len()).sum();
        let problems: usize = communities.iter().map(|c| c.problems.len()).sum();
        info!("indexed {packages} packages in {} communities, {problems} files skipped", communities.len());
        Index { communities, chunks }
    }

    fn build_community(
        &mut self,
        listing: &Listing,
        downloads: &HashMap<String, u64>,
        likes: &HashMap<String, u64>,
        chunks: &mut HashMap<(String, String), Chunk>,
        live: &mut HashSet<PathBuf>,
    ) -> Community {
        let config = Arc::clone(&self.config);
        let cfg: Option<&CommunityConfig> = config.community(&listing.id);
        let default_owner = cfg.and_then(|c| c.default_owner.as_deref());
        let mut problems = Vec::new();

        let metadata = match &listing.metadata {
            None => Metadata::new(),
            Some(stamp) => {
                live.insert(stamp.path.clone());
                match self.cached_metadata(stamp) {
                    Ok(m) => m,
                    Err(error) => {
                        problems.push(Problem { file: metadata::FILE_NAME.into(), error });
                        Metadata::new()
                    }
                }
            }
        };

        let mut by_package: BTreeMap<(String, String), Vec<Arc<PackageFile>>> = BTreeMap::new();
        let mut seen: HashMap<String, String> = HashMap::new();
        for stamp in &listing.zips {
            live.insert(stamp.path.clone());
            let file_name = stamp.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            match self.cached_zip(stamp, default_owner) {
                Err(error) => problems.push(Problem { file: file_name, error }),
                Ok(file) => {
                    let full_name = file.manifest().full_name(&file.owner);
                    if let Some(first) = seen.get(&full_name) {
                        let error = format!("{full_name} is already provided by {first}");
                        warn!(community = %listing.id, file = %file_name, "skipped: {error}");
                        problems.push(Problem { file: file_name, error });
                        continue;
                    }
                    seen.insert(full_name, file_name);
                    let key = (file.owner.clone(), file.manifest().name.clone());
                    by_package.entry(key).or_default().push(file);
                }
            }
        }

        let mut packages: Vec<Package> = by_package
            .into_iter()
            .map(|((owner, name), files)| {
                let meta = metadata.get(&format!("{owner}-{name}"));
                make_package(&listing.id, owner, name, files, meta, downloads)
            })
            .collect();
        packages.sort_by(|a, b| {
            b.pinned.cmp(&a.pinned).then(b.date_updated.cmp(&a.date_updated)).then(a.full_name.cmp(&b.full_name))
        });
        let by_id = packages.iter().enumerate().map(|(i, p)| (p.full_name.clone(), i)).collect();
        let categories = categories(cfg, &packages);

        let package_json: Vec<Vec<u8>> = packages
            .iter()
            .map(|p| {
                let likes = likes.get(&download_key(&listing.id, &p.full_name)).copied().unwrap_or(0);
                v1::package_json(&listing.id, p, likes, &self.urls)
            })
            .collect();
        let v1_json = Bytes::from(json_array(&package_json));
        let previous = self.previous.as_ref().and_then(|i| i.community(&listing.id));
        let last_modified = match previous {
            Some(p) if p.v1_json == v1_json => p.last_modified,
            _ => SystemTime::now(),
        };
        let mut chunk_hashes = Vec::new();
        for group in package_json.chunks(self.config.listing_chunk_size) {
            let bytes = gzip(&json_array(group));
            let hash = sha256_hex(&bytes)[..32].to_string();
            chunks.insert((listing.id.clone(), hash.clone()), Chunk { bytes: bytes.into(), last_modified });
            chunk_hashes.push(hash);
        }
        let chunk_urls: Vec<String> = chunk_hashes.iter().map(|h| self.urls.listing_chunk(&listing.id, h)).collect();
        let v1_index = gzip(&serde_json::to_vec(&chunk_urls).expect("strings serialize")).into();

        let known = art::known(&listing.id);
        let game = strata_game(&listing.id);
        let strata_modpacks = cfg.and_then(|c| c.strata_modpacks).unwrap_or(game.is_some());
        let mod_kinds = cfg
            .and_then(|c| c.mod_kinds.clone())
            .or_else(|| game.map(|g| g.mod_kinds.to_vec()))
            .unwrap_or_else(|| DEFAULT_KINDS.to_vec());
        let config_dirs = cfg
            .and_then(|c| c.config_dirs.clone())
            .or_else(|| game.map(|g| g.config_dirs.iter().map(|d| d.to_string()).collect()))
            .unwrap_or_else(|| vec![DEFAULT_CONFIG_DIR.to_string()]);
        Community {
            id: listing.id.clone(),
            name: cfg
                .and_then(|c| c.name.clone())
                .or_else(|| game.map(|g| g.name.to_string()))
                .or_else(|| known.map(|(name, _)| name.to_string()))
                .unwrap_or_else(|| listing.id.clone()),
            discord_url: cfg.and_then(|c| c.discord_url.clone()),
            wiki_url: cfg.and_then(|c| c.wiki_url.clone()),
            steam_app_id: cfg
                .and_then(|c| c.steam_app_id)
                .or_else(|| game.and_then(|g| g.steam_app_id))
                .or(known.map(|(_, app)| app)),
            serves_packages: listing.packages,
            strata_modpacks,
            nexus_domain: cfg
                .and_then(|c| c.nexus_domain.clone())
                .or_else(|| game.and_then(|g| g.nexus_domain).map(str::to_string)),
            modpacks: PackRules::new(mod_kinds, config_dirs, strata_modpacks),
            categories,
            packages,
            by_id,
            problems,
            v1_json,
            v1_index,
            chunk_hashes,
            last_modified,
        }
    }

    fn cached_zip(&mut self, stamp: &Stamp, default_owner: Option<&str>) -> Result<Arc<PackageFile>, String> {
        if let Some((cached, result)) = self.zips.get(&stamp.path)
            && cached == stamp
        {
            return result.clone();
        }
        let result = read_package_file(&stamp.path, default_owner).map(Arc::new);
        if let Err(e) = &result {
            warn!(file = %stamp.path.display(), "skipped: {e}");
        }
        self.zips.insert(stamp.path.clone(), (stamp.clone(), result.clone()));
        result
    }

    fn cached_metadata(&mut self, stamp: &Stamp) -> Result<Metadata, String> {
        if let Some((cached, result)) = self.metadata.get(&stamp.path)
            && cached == stamp
        {
            return result.clone();
        }
        let result = metadata::load(&stamp.path);
        if let Err(e) = &result {
            warn!(file = %stamp.path.display(), "ignored: {e}");
        }
        self.metadata.insert(stamp.path.clone(), (stamp.clone(), result.clone()));
        result
    }
}

fn make_package(
    community: &str,
    owner: String,
    name: String,
    mut files: Vec<Arc<PackageFile>>,
    meta: Option<&PackageMeta>,
    downloads: &HashMap<String, u64>,
) -> Package {
    files.sort_by_key(|f| Reverse(f.manifest().version));
    let versions: Vec<PackageVersion> = files
        .into_iter()
        .map(|file| {
            let full_name = file.manifest().full_name(&file.owner);
            PackageVersion {
                uuid: stable_uuid(community, &full_name),
                downloads: downloads.get(&download_key(community, &full_name)).copied().unwrap_or(0),
                date_created: file.modified.into(),
                full_name,
                file,
            }
        })
        .collect();
    let meta = meta.cloned().unwrap_or_default();
    let full_name = format!("{owner}-{name}");
    Package {
        uuid: stable_uuid(community, &full_name),
        date_created: versions.iter().map(|v| v.date_created).min().expect("a package has versions"),
        date_updated: versions.iter().map(|v| v.date_created).max().expect("a package has versions"),
        total_downloads: versions.iter().map(|v| v.downloads).sum(),
        categories: meta.categories.unwrap_or_default(),
        pinned: meta.pinned.unwrap_or(false),
        deprecated: meta.deprecated.unwrap_or(false),
        nsfw: meta.nsfw.unwrap_or(false),
        donation_link: meta.donation_link,
        owner,
        name,
        full_name,
        versions,
    }
}

/// Configured categories first, then any others that packages use.
fn categories(cfg: Option<&CommunityConfig>, packages: &[Package]) -> Vec<Category> {
    let mut names: Vec<String> = cfg.map(|c| c.categories.clone()).unwrap_or_default();
    let mut extra: Vec<&String> = packages.iter().flat_map(|p| &p.categories).filter(|c| !names.contains(c)).collect();
    extra.sort();
    extra.dedup();
    names.extend(extra.into_iter().cloned());
    names
        .into_iter()
        .map(|name| Category {
            package_count: packages.iter().filter(|p| p.categories.contains(&name)).count(),
            slug: slugify(&name),
            name,
        })
        .collect()
}

/// Listing ids are usually random v4 UUIDs. These are derived from the name so they survive restarts.
fn stable_uuid(community: &str, full_name: &str) -> Uuid {
    let digest = Sha256::digest(format!("{community}/{full_name}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_random_bytes(bytes).into_uuid()
}

fn zip_stamps(dir: &Path) -> Vec<Stamp> {
    let mut stamps: Vec<Stamp> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            !name.starts_with('.') && name.ends_with(".zip")
        })
        .filter_map(|e| stamp(&e.path()))
        .collect();
    stamps.sort_by(|a, b| a.path.cmp(&b.path));
    stamps
}

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = fs::metadata(path).ok().filter(|m| m.is_file())?;
    Some(Stamp { path: path.to_path_buf(), len: meta.len(), modified: meta.modified().ok()? })
}

fn json_array(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::with_capacity(items.iter().map(|i| i.len() + 1).sum::<usize>() + 2);
    out.push(b'[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend_from_slice(item);
    }
    out.push(b']');
    out
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).expect("writing to memory");
    encoder.finish().expect("writing to memory")
}

pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    #[test]
    fn slugs_match_django() {
        assert_eq!(slugify("Hildir's Request Update"), "hildirs-request-update");
        assert_eq!(slugify("Client-side"), "client-side");
        assert_eq!(slugify("  NPCs  "), "npcs");
        assert_eq!(slugify("A -- B"), "a-b");
        assert!(slugify("日本").starts_with("category-"));
    }

    #[test]
    fn dates_use_listing_formats() {
        let t: DateTime<Utc> = "2021-02-14T18:07:34.498403Z".parse().unwrap();
        assert_eq!(v1_date(t), "2021-02-14T18:07:34.498403+00:00");
        assert_eq!(api_date(t), "2021-02-14T18:07:34.498403Z");
    }

    #[tokio::test]
    async fn groups_versions_and_reports_problems() {
        let server = TestServer::new(
            |c| {
                c.communities.push(CommunityConfig {
                    identifier: "valheim".into(),
                    name: Some("Valheim".into()),
                    default_owner: Some("House".into()),
                    categories: vec!["Tools".into(), "Libraries".into()],
                    ..Default::default()
                })
            },
            &[
                ("valheim/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[])),
                ("valheim/Team-Mod-1.10.0.zip", package_zip("Mod", "1.10.0", &[])),
                ("valheim/Team-Mod-1.2.0.zip", package_zip("Mod", "1.2.0", &[])),
                ("valheim/House-Thing-0.1.0.zip", package_zip("Thing", "0.1.0", &[])),
                ("valheim/house-thing.zip", package_zip("Thing", "0.1.0", &[])),
                ("valheim/broken.zip", b"not a zip".to_vec()),
                ("valheim/notes.txt", b"ignored".to_vec()),
                ("valheim/packages.yaml", b"Team-Mod:\n  categories: [Tools, Gear]\n  pinned: true\n".to_vec()),
                ("Bad Folder/x.zip", package_zip("X", "1.0.0", &[])),
                ("other/Team-Mod-3.0.0.zip", package_zip("Mod", "3.0.0", &[])),
            ],
        )
        .await;
        let index = server.state.index();
        let ids: Vec<&str> = index.communities.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["valheim", "other"]);

        let valheim = index.community("valheim").unwrap();
        assert_eq!(valheim.name, "Valheim");
        let names: Vec<&str> = valheim.packages.iter().map(|p| p.full_name.as_str()).collect();
        assert_eq!(names, ["Team-Mod", "House-Thing"], "pinned first");
        let versions: Vec<&str> =
            valheim.packages[0].versions.iter().map(|v| v.file.manifest().version_number.as_str()).collect();
        assert_eq!(versions, ["1.10.0", "1.2.0", "1.0.0"], "newest first, compared as numbers");
        assert!(valheim.package("Team", "Mod").unwrap().pinned);

        let mut problems: Vec<(&str, &str)> =
            valheim.problems.iter().map(|p| (p.file.as_str(), p.error.as_str())).collect();
        problems.sort();
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert_eq!(problems[0].0, "broken.zip");
        assert_eq!(problems[1].0, "house-thing.zip");
        assert!(problems[1].1.contains("already provided by House-Thing-0.1.0.zip"), "{}", problems[1].1);

        let cats: Vec<(&str, &str, usize)> =
            valheim.categories.iter().map(|c| (c.name.as_str(), c.slug.as_str(), c.package_count)).collect();
        assert_eq!(cats, [("Tools", "tools", 1), ("Libraries", "libraries", 0), ("Gear", "gear", 1)]);

        let other = index.community("other").unwrap();
        assert_eq!(other.packages[0].uuid.get_version_num(), 4);
        assert_ne!(other.packages[0].uuid, valheim.package("Team", "Mod").unwrap().uuid);
    }

    #[tokio::test]
    async fn search_filters_sorts_and_pages() {
        let server = TestServer::new(
            |_| {},
            &[
                ("v/A-Zeta-1.0.0.zip", package_zip("Zeta", "1.0.0", &[])),
                ("v/A-alpha-1.0.0.zip", package_zip("alpha", "1.0.0", &[])),
                ("v/B-Mid-1.0.0.zip", package_zip("Mid", "1.0.0", &[])),
                ("v/packages.yaml", b"B-Mid:\n  categories: [Tools]\n".to_vec()),
            ],
        )
        .await;
        let index = server.state.index();
        let c = index.community("v").unwrap();
        let names = |s: Search| c.search(&s).1.iter().map(|p| p.name.clone()).collect::<Vec<_>>();
        let all = |sort| Search { q: "", category: None, sort, page: 1, per_page: 50 };
        assert_eq!(names(all(Sort::Name)), ["alpha", "Mid", "Zeta"]);
        assert_eq!(names(Search { q: "ZET", ..all(Sort::Name) }), ["Zeta"]);
        assert_eq!(names(Search { q: "b-", ..all(Sort::Name) }), ["Mid"], "matches the owner too");
        assert_eq!(names(Search { category: Some("tools"), ..all(Sort::Name) }), ["Mid"]);
        assert!(names(Search { category: Some("nope"), ..all(Sort::Name) }).is_empty());
        let (total, page) = c.search(&Search { page: 2, per_page: 2, ..all(Sort::Name) });
        assert_eq!((total, page.len(), page[0].name.as_str()), (3, 1, "Zeta"));
        assert_eq!(Sort::parse("downloads"), Some(Sort::Downloads));
        assert_eq!(Sort::parse("bogus"), None);
    }

    #[tokio::test]
    async fn default_owner_and_unchanged_files_are_not_reread() {
        let server = TestServer::new(
            |c| {
                c.communities.push(CommunityConfig {
                    identifier: "v".into(),
                    default_owner: Some("House".into()),
                    ..Default::default()
                })
            },
            &[("v/thing.zip", package_zip("Thing", "1.0.0", &[]))],
        )
        .await;
        assert!(server.state.index().community("v").unwrap().package("House", "Thing").is_some());
        let before = Arc::as_ptr(&server.state.index());
        server.rescan().await;
        assert_eq!(before, Arc::as_ptr(&server.state.index()), "nothing changed, so no rebuild");
    }
}
