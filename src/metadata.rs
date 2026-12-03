//! `packages.yaml`: listing metadata the zips do not carry (categories, pinned, deprecated, nsfw,
//! donation link), keyed by `Owner-Name`. A publish may carry the same data as `packages.json`.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::is_http_url;
use crate::manifest::PackageRef;

pub const FILE_NAME: &str = "packages.yaml";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PackageMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub categories: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deprecated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nsfw: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub donation_link: Option<String>,
}

pub type Metadata = BTreeMap<String, PackageMeta>;

pub fn parse_yaml(text: &str) -> Result<Metadata, String> {
    let parsed: Option<Metadata> = serde_yaml_ng::from_str(text).map_err(|e| e.to_string())?;
    let metadata = parsed.unwrap_or_default();
    validate(&metadata)?;
    Ok(metadata)
}

pub fn parse_json(bytes: &[u8]) -> Result<Metadata, String> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let metadata: Metadata = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    validate(&metadata)?;
    Ok(metadata)
}

pub fn load(path: &Path) -> Result<Metadata, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_yaml(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Metadata::new()),
        Err(e) => Err(e.to_string()),
    }
}

/// Fields present in `update` replace the stored ones; absent fields are kept.
pub fn merge(into: &mut Metadata, update: Metadata) {
    for (key, u) in update {
        let entry = into.entry(key).or_default();
        if u.categories.is_some() {
            entry.categories = u.categories;
        }
        if u.pinned.is_some() {
            entry.pinned = u.pinned;
        }
        if u.deprecated.is_some() {
            entry.deprecated = u.deprecated;
        }
        if u.nsfw.is_some() {
            entry.nsfw = u.nsfw;
        }
        if u.donation_link.is_some() {
            entry.donation_link = u.donation_link;
        }
    }
}

pub fn to_yaml(metadata: &Metadata) -> String {
    serde_yaml_ng::to_string(metadata).expect("metadata always serializes")
}

/// Rewrites the file; the server only does this for publishes and package-page actions.
pub fn save(path: &Path, metadata: &Metadata) -> std::io::Result<()> {
    let text = format!(
        "# Rewritten by Strata Mod Host when a publish or a package page changes package metadata; comments here are not \
         kept.\n{}",
        to_yaml(metadata)
    );
    crate::server::write_atomic(path, text.as_bytes())
}

fn validate(metadata: &Metadata) -> Result<(), String> {
    for (key, meta) in metadata {
        if PackageRef::parse(key).is_none_or(|r| r.version.is_some()) {
            return Err(format!("{key:?} is not an Owner-Name package id"));
        }
        if let Some(link) = &meta.donation_link
            && !is_http_url(link)
        {
            return Err(format!("{key}: donation_link must be an http(s) URL"));
        }
        if meta.categories.iter().flatten().any(|c| c.trim().is_empty()) {
            return Err(format!("{key}: categories must not be empty strings"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_yaml_and_tolerates_an_empty_file() {
        let m = parse_yaml("Team-Mod:\n  categories: [Tools, Server-side]\n  pinned: true\n").unwrap();
        let meta = &m["Team-Mod"];
        assert_eq!(meta.categories.as_deref(), Some(&["Tools".to_string(), "Server-side".to_string()][..]));
        assert_eq!(meta.pinned, Some(true));
        assert_eq!(meta.nsfw, None);
        assert!(parse_yaml("").unwrap().is_empty());
        assert!(parse_yaml("# only a comment\n").unwrap().is_empty());
    }

    #[test]
    fn rejects_bad_entries() {
        assert!(parse_yaml("Team-Mod-1.0.0:\n  pinned: true\n").is_err());
        assert!(parse_yaml("Team-Mod:\n  pinnd: true\n").is_err());
        assert!(parse_yaml("Team-Mod:\n  donation_link: ftp://x\n").is_err());
        assert!(parse_yaml("Team-Mod:\n  categories: ['']\n").is_err());
        assert!(parse_json(br#"{"Team": {}}"#).is_err());
    }

    #[test]
    fn json_merges_into_yaml() {
        let mut stored = parse_yaml("Team-Mod:\n  categories: [Tools]\n  pinned: true\n").unwrap();
        let update =
            parse_json(br#"{"Team-Mod": {"categories": ["Libraries"]}, "Team-New": {"nsfw": false}}"#).unwrap();
        merge(&mut stored, update);
        let round_trip = parse_yaml(&to_yaml(&stored)).unwrap();
        assert_eq!(round_trip, stored);
        assert_eq!(stored["Team-Mod"].categories.as_deref(), Some(&["Libraries".to_string()][..]));
        assert_eq!(stored["Team-Mod"].pinned, Some(true));
        assert_eq!(stored["Team-New"].nsfw, Some(false));
    }
}
