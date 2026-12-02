//! `manifest.json` validation, following Thunderstore's manifest-v1 rules plus two optional
//! fields of this server: `incompatibilities` and `load_priority`.

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::config::is_http_url;

const MAX_NAME_CHARS: usize = 128;
const MAX_VERSION_CHARS: usize = 16;
const MAX_DESCRIPTION_CHARS: usize = 250;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(pub u64, pub u64, pub u64);

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let mut parts = s.split('.');
        let v = Version(number(parts.next()?)?, number(parts.next()?)?, number(parts.next()?)?);
        parts.next().is_none().then_some(v)
    }
}

fn number(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Owner (team) and package names. `-` is excluded because dependency strings split on it.
pub fn is_name(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `Owner-Name` or `Owner-Name-1.2.3`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageRef {
    pub owner: String,
    pub name: String,
    pub version: Option<(Version, String)>,
}

impl PackageRef {
    pub fn parse(s: &str) -> Option<PackageRef> {
        let parts: Vec<&str> = s.split('-').collect();
        let (owner, name, version) = match parts.as_slice() {
            [owner, name] => (owner, name, None),
            [owner, name, version] => (owner, name, Some((Version::parse(version)?, version.to_string()))),
            _ => return None,
        };
        (is_name(owner) && is_name(name)).then(|| PackageRef {
            owner: owner.to_string(),
            name: name.to_string(),
            version,
        })
    }

    pub fn package_id(&self) -> String {
        format!("{}-{}", self.owner, self.name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    pub name: String,
    pub version_number: String,
    pub version: Version,
    pub website_url: String,
    pub description: String,
    pub dependencies: Vec<String>,
    pub incompatibilities: Vec<String>,
    pub load_priority: Option<i32>,
}

impl Manifest {
    /// Every problem found is reported, joined with "; ".
    pub fn parse(bytes: &[u8]) -> Result<Manifest, String> {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let value: Value =
            serde_json::from_slice(bytes).map_err(|e| format!("manifest.json is not valid JSON: {e}"))?;
        let Value::Object(map) = value else {
            return Err("manifest.json must be a JSON object".into());
        };
        let mut errors = Vec::new();
        let name = string_field(&map, "name", &mut errors);
        let version_number = string_field(&map, "version_number", &mut errors);
        let website_url = string_field(&map, "website_url", &mut errors);
        let description = string_field(&map, "description", &mut errors);
        let dependencies = string_list(&map, "dependencies", true, &mut errors);
        let incompatibilities = string_list(&map, "incompatibilities", false, &mut errors);
        let load_priority = match map.get("load_priority") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let n = v.as_i64().and_then(|n| i32::try_from(n).ok());
                if n.is_none() {
                    errors.push("`load_priority` must be a whole number".into());
                }
                n
            }
        };

        if let Some(name) = &name {
            if !is_name(name) {
                errors.push(format!("`name` may only use letters, digits and _, got {name:?}"));
            } else if name.chars().count() > MAX_NAME_CHARS {
                errors.push(format!("`name` is longer than {MAX_NAME_CHARS} characters"));
            }
        }
        let version = version_number.as_deref().and_then(|v| {
            let parsed = Version::parse(v).filter(|_| v.len() <= MAX_VERSION_CHARS);
            if parsed.is_none() {
                errors.push(format!("`version_number` must look like 1.2.3, got {v:?}"));
            }
            parsed
        });
        if let Some(url) = &website_url
            && !url.is_empty()
            && !is_http_url(url)
        {
            errors.push(format!("`website_url` must be empty or an http(s) URL, got {url:?}"));
        }
        if let Some(d) = &description {
            let n = d.chars().count();
            if n > MAX_DESCRIPTION_CHARS {
                errors.push(format!("`description` is {n} characters; the limit is {MAX_DESCRIPTION_CHARS}"));
            }
        }
        check_refs("dependencies", &dependencies, true, &mut errors);
        check_refs("incompatibilities", &incompatibilities, false, &mut errors);

        match (name, version_number, version, website_url, description) {
            (Some(name), Some(version_number), Some(version), Some(website_url), Some(description))
                if errors.is_empty() =>
            {
                Ok(Manifest {
                    name,
                    version_number,
                    version,
                    website_url,
                    description,
                    dependencies,
                    incompatibilities,
                    load_priority,
                })
            }
            _ => Err(errors.join("; ")),
        }
    }

    pub fn full_name(&self, owner: &str) -> String {
        format!("{owner}-{}-{}", self.name, self.version_number)
    }

    /// The owner is only known once the zip's file name or the community config is read.
    pub fn check_owner(&self, owner: &str) -> Result<(), String> {
        let refers_to_self = |s: &String| PackageRef::parse(s).is_some_and(|r| r.owner == owner && r.name == self.name);
        if self.dependencies.iter().any(refers_to_self) {
            return Err("the package lists itself in `dependencies`".into());
        }
        if self.incompatibilities.iter().any(refers_to_self) {
            return Err("the package lists itself in `incompatibilities`".into());
        }
        Ok(())
    }
}

fn string_field(map: &Map<String, Value>, key: &str, errors: &mut Vec<String>) -> Option<String> {
    match map.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            errors.push(format!("`{key}` must be a string"));
            None
        }
        None => {
            errors.push(format!("`{key}` is missing"));
            None
        }
    }
}

fn string_list(map: &Map<String, Value>, key: &str, required: bool, errors: &mut Vec<String>) -> Vec<String> {
    let items = match map.get(key) {
        Some(Value::Array(items)) => items,
        None if !required => return Vec::new(),
        None => {
            errors.push(format!("`{key}` is missing"));
            return Vec::new();
        }
        Some(_) => {
            errors.push(format!("`{key}` must be a list of strings"));
            return Vec::new();
        }
    };
    let strings: Vec<String> = items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect();
    if strings.len() != items.len() {
        errors.push(format!("`{key}` must be a list of strings"));
    }
    strings
}

fn check_refs(key: &str, refs: &[String], need_version: bool, errors: &mut Vec<String>) {
    let mut seen = HashSet::new();
    for s in refs {
        match PackageRef::parse(s) {
            Some(r) if need_version && r.version.is_none() => {
                errors.push(format!("`{key}` entry {s:?} must look like Owner-Name-1.2.3"))
            }
            Some(r) => {
                if !seen.insert(r.package_id()) {
                    errors.push(format!("`{key}` lists {} more than once", r.package_id()));
                }
            }
            None if need_version => errors.push(format!("`{key}` entry {s:?} must look like Owner-Name-1.2.3")),
            None => errors.push(format!("`{key}` entry {s:?} must look like Owner-Name or Owner-Name-1.2.3")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> Value {
        json!({
            "name": "Cool_Mod",
            "version_number": "1.2.3",
            "website_url": "https://example.com/cool",
            "description": "Does cool things.",
            "dependencies": ["denikson-BepInExPack_Valheim-5.4.2333"]
        })
    }

    fn parse(v: &Value) -> Result<Manifest, String> {
        Manifest::parse(v.to_string().as_bytes())
    }

    fn with(key: &str, value: Value) -> Value {
        let mut v = base();
        v[key] = value;
        v
    }

    fn without(key: &str) -> Value {
        let mut v = base();
        v.as_object_mut().unwrap().remove(key);
        v
    }

    #[test]
    fn valid_manifest() {
        let m = parse(&base()).unwrap();
        assert_eq!(m.name, "Cool_Mod");
        assert_eq!(m.version, Version(1, 2, 3));
        assert_eq!(m.full_name("Me"), "Me-Cool_Mod-1.2.3");
        assert!(m.incompatibilities.is_empty());
        assert_eq!(m.load_priority, None);
    }

    #[test]
    fn utf8_bom_is_tolerated() {
        let mut bytes = b"\xEF\xBB\xBF".to_vec();
        bytes.extend(base().to_string().as_bytes());
        assert!(Manifest::parse(&bytes).is_ok());
    }

    #[test]
    fn every_required_field() {
        for key in ["name", "version_number", "website_url", "description", "dependencies"] {
            let err = parse(&without(key)).unwrap_err();
            assert!(err.contains(&format!("`{key}` is missing")), "{key}: {err}");
        }
    }

    #[test]
    fn wrong_types() {
        assert!(parse(&with("name", json!(5))).unwrap_err().contains("`name` must be a string"));
        assert!(parse(&with("dependencies", json!("a-b-1.0.0"))).unwrap_err().contains("list of strings"));
        assert!(parse(&with("dependencies", json!([1]))).unwrap_err().contains("list of strings"));
        assert!(Manifest::parse(b"[1]").unwrap_err().contains("JSON object"));
        assert!(Manifest::parse(b"{nope").unwrap_err().contains("not valid JSON"));
    }

    #[test]
    fn names_and_versions() {
        assert!(parse(&with("name", json!("Cool-Mod"))).is_err());
        assert!(parse(&with("name", json!("Cool Mod"))).is_err());
        assert!(parse(&with("name", json!(""))).is_err());
        assert!(parse(&with("name", json!("a".repeat(129)))).is_err());
        for bad in ["1.2", "1.2.3.4", "v1.2.3", "1.2.x", "1..3", "000000000000001.2.3"] {
            assert!(parse(&with("version_number", json!(bad))).is_err(), "{bad}");
        }
    }

    #[test]
    fn description_limit_counts_characters() {
        assert!(parse(&with("description", json!("ö".repeat(250)))).is_ok());
        let err = parse(&with("description", json!("a".repeat(251)))).unwrap_err();
        assert!(err.contains("251 characters"), "{err}");
    }

    #[test]
    fn website_url() {
        assert!(parse(&with("website_url", json!(""))).is_ok());
        assert!(parse(&with("website_url", json!("javascript:alert(1)"))).is_err());
    }

    #[test]
    fn dependencies() {
        assert!(parse(&with("dependencies", json!(["Owner-Name"]))).is_err());
        assert!(parse(&with("dependencies", json!(["Owner-Name-1.0"]))).is_err());
        let dup = with("dependencies", json!(["A-B-1.0.0", "A-B-2.0.0"]));
        assert!(parse(&dup).unwrap_err().contains("more than once"));
        let m = parse(&with("dependencies", json!(["Me-Cool_Mod-1.0.0"]))).unwrap();
        assert!(m.check_owner("Me").unwrap_err().contains("itself"));
        assert!(m.check_owner("Someone").is_ok());
    }

    #[test]
    fn incompatibilities() {
        let m = parse(&with("incompatibilities", json!(["Other-Mod", "Third-Mod-2.0.1"]))).unwrap();
        assert_eq!(m.incompatibilities, ["Other-Mod", "Third-Mod-2.0.1"]);
        assert!(parse(&with("incompatibilities", json!(["Other"]))).is_err());
        assert!(parse(&with("incompatibilities", json!(["Other-Mod-1"]))).is_err());
        assert!(parse(&with("incompatibilities", json!(["A-B", "A-B-1.0.0"]))).is_err());
        assert!(parse(&with("incompatibilities", json!("A-B"))).is_err());
        let own = parse(&with("incompatibilities", json!(["Me-Cool_Mod"]))).unwrap();
        assert!(own.check_owner("Me").is_err());
    }

    #[test]
    fn load_priority() {
        assert_eq!(parse(&with("load_priority", json!(-5))).unwrap().load_priority, Some(-5));
        assert_eq!(parse(&with("load_priority", json!(null))).unwrap().load_priority, None);
        assert!(parse(&with("load_priority", json!(1.5))).is_err());
        assert!(parse(&with("load_priority", json!("3"))).is_err());
        assert!(parse(&with("load_priority", json!(1u64 << 40))).is_err());
    }

    #[test]
    fn package_refs() {
        let r = PackageRef::parse("A_1-B-1.2.3").unwrap();
        assert_eq!((r.owner.as_str(), r.name.as_str()), ("A_1", "B"));
        assert_eq!(r.version.unwrap().0, Version(1, 2, 3));
        assert!(PackageRef::parse("A-B").unwrap().version.is_none());
        for bad in ["A", "A-", "-B", "A-B-C-D", "A-B-1.2", "A.B-C"] {
            assert!(PackageRef::parse(bad).is_none(), "{bad}");
        }
    }
}
