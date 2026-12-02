//! Reading one Thunderstore-format package zip.

use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use bytes::Bytes;
use zip::ZipArchive;

use crate::manifest::{Manifest, PackageRef, is_name};

// Caps on what is read out of a zip, so a crafted entry cannot exhaust memory.
const MANIFEST_CAP: u64 = 1 << 20;
const ICON_CAP: u64 = 4 << 20;
const MARKDOWN_CAP: u64 = 2 << 20;

#[derive(Debug, Clone)]
pub struct Contents {
    pub manifest: Manifest,
    pub icon: Bytes,
    pub readme: String,
    pub changelog: Option<String>,
}

#[derive(Debug)]
pub struct PackageFile {
    pub owner: String,
    pub contents: Contents,
    pub path: PathBuf,
    pub file_size: u64,
    pub modified: SystemTime,
}

impl PackageFile {
    pub fn manifest(&self) -> &Manifest {
        &self.contents.manifest
    }
}

pub fn read_package_file(path: &Path, fallback_owner: Option<&str>) -> Result<PackageFile, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    let contents = read_contents(BufReader::new(file))?;
    let file_name = path.file_name().map(|n| n.to_string_lossy());
    let owner = resolve_owner(file_name.as_deref(), &contents.manifest, fallback_owner)?;
    contents.manifest.check_owner(&owner)?;
    Ok(PackageFile {
        owner,
        contents,
        path: path.to_path_buf(),
        file_size: meta.len(),
        modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
    })
}

pub fn read_contents<R: Read + Seek>(reader: R) -> Result<Contents, String> {
    let mut zip = ZipArchive::new(reader).map_err(|e| format!("not a readable zip: {e}"))?;
    let manifest =
        read_root(&mut zip, "manifest.json", MANIFEST_CAP)?.ok_or("manifest.json is missing from the zip root")?;
    let manifest = Manifest::parse(&manifest)?;
    let icon = read_root(&mut zip, "icon.png", ICON_CAP)?.ok_or("icon.png is missing from the zip root")?;
    match png_size(&icon) {
        Some((256, 256)) => {}
        Some((w, h)) => return Err(format!("icon.png is {w}x{h}; it must be 256x256")),
        None => return Err("icon.png is not a PNG image".into()),
    }
    let readme = read_root(&mut zip, "README.md", MARKDOWN_CAP)?.ok_or("README.md is missing from the zip root")?;
    let readme = String::from_utf8(readme).map_err(|_| "README.md is not UTF-8 text")?;
    let changelog = read_root(&mut zip, "CHANGELOG.md", MARKDOWN_CAP)?
        .map(|c| String::from_utf8(c).map_err(|_| "CHANGELOG.md is not UTF-8 text"))
        .transpose()?;
    Ok(Contents { manifest, icon: icon.into(), readme, changelog })
}

/// True when the zip has a `manifest.json` at its root, i.e. it is a package rather than a bundle.
pub fn has_root_manifest<R: Read + Seek>(zip: &ZipArchive<R>) -> bool {
    root_index(zip, "manifest.json").is_some()
}

fn root_index<R: Read + Seek>(zip: &ZipArchive<R>, name: &str) -> Option<usize> {
    (0..zip.len()).find(|&i| zip.name_for_index(i).and_then(Result::ok).is_some_and(|n| n.eq_ignore_ascii_case(name)))
}

fn read_root<R: Read + Seek>(zip: &mut ZipArchive<R>, name: &str, cap: u64) -> Result<Option<Vec<u8>>, String> {
    let Some(index) = root_index(zip, name) else {
        return Ok(None);
    };
    let entry = zip.by_index(index).map_err(|e| format!("{name}: {e}"))?;
    let mut buf = Vec::new();
    entry.take(cap + 1).read_to_end(&mut buf).map_err(|e| format!("{name}: {e}"))?;
    if buf.len() as u64 > cap {
        return Err(format!("{name} is larger than {} MiB", cap >> 20));
    }
    Ok(Some(buf))
}

/// Width and height from a PNG's IHDR chunk.
pub fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 24 || &b[..8] != b"\x89PNG\r\n\x1a\n" || &b[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(b[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(b[20..24].try_into().ok()?);
    Some((w, h))
}

/// The owner comes from a file named like Thunderstore's downloads (`Owner-Name-1.2.3.zip`),
/// otherwise from `fallback` (the community's `default_owner`, or the publisher's team).
pub fn resolve_owner(file_name: Option<&str>, manifest: &Manifest, fallback: Option<&str>) -> Result<String, String> {
    let stem = file_name.and_then(|f| {
        let (stem, ext) = f.rsplit_once('.')?;
        ext.eq_ignore_ascii_case("zip").then_some(stem)
    });
    if let Some(r) = stem.and_then(PackageRef::parse)
        && let Some((_, version)) = &r.version
    {
        if r.name != manifest.name || *version != manifest.version_number {
            return Err(format!(
                "the file name says {} {version} but manifest.json says {} {}",
                r.name, manifest.name, manifest.version_number
            ));
        }
        return Ok(r.owner);
    }
    match fallback {
        Some(owner) if is_name(owner) => Ok(owner.to_string()),
        _ => {
            Err("cannot tell the owner: name the file Owner-Name-Version.zip or set default_owner for the community"
                .into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use std::io::Cursor;

    fn contents(files: &[(&str, &[u8])]) -> Result<Contents, String> {
        read_contents(Cursor::new(zip_bytes(files)))
    }

    #[test]
    fn valid_package() {
        let c = read_contents(Cursor::new(package_zip("Mod", "1.0.0", &[]))).unwrap();
        assert_eq!(c.manifest.name, "Mod");
        assert_eq!(c.changelog, None);
        assert_eq!(png_size(&c.icon), Some((256, 256)));
    }

    #[test]
    fn root_files_are_found_case_insensitively_and_changelog_is_read() {
        let m = manifest("Mod", "1.0.0", &[]);
        let icon = png(256, 256);
        let c = contents(&[
            ("Manifest.json", m.as_bytes()),
            ("ICON.png", &icon),
            ("readme.md", b"# Hi"),
            ("CHANGELOG.md", b"## 1.0.0"),
            ("plugins/Mod.dll", b"x"),
        ])
        .unwrap();
        assert_eq!(c.readme, "# Hi");
        assert_eq!(c.changelog.as_deref(), Some("## 1.0.0"));
    }

    #[test]
    fn missing_or_bad_files() {
        let m = manifest("Mod", "1.0.0", &[]);
        let icon = png(256, 256);
        let small = png(128, 128);
        type Files<'a> = &'a [(&'a str, &'a [u8])];
        let cases: [(Files, &str); 6] = [
            (&[("icon.png", &icon), ("README.md", b"x")], "manifest.json is missing"),
            (&[("manifest.json", m.as_bytes()), ("README.md", b"x")], "icon.png is missing"),
            (&[("manifest.json", m.as_bytes()), ("icon.png", &small), ("README.md", b"x")], "128x128"),
            (&[("manifest.json", m.as_bytes()), ("icon.png", b"GIF89a"), ("README.md", b"x")], "not a PNG"),
            (&[("manifest.json", m.as_bytes()), ("icon.png", &icon)], "README.md is missing"),
            (
                &[("sub/manifest.json", m.as_bytes()), ("icon.png", &icon), ("README.md", b"x")],
                "manifest.json is missing",
            ),
        ];
        for (files, expected) in cases {
            let err = contents(files).unwrap_err();
            assert!(err.contains(expected), "{expected}: {err}");
        }
        assert!(read_contents(Cursor::new(b"not a zip".to_vec())).unwrap_err().contains("not a readable zip"));
        let bad = contents(&[("manifest.json", b"{}"), ("icon.png", &icon), ("README.md", b"x")]).unwrap_err();
        assert!(bad.contains("`name` is missing"), "{bad}");
    }

    #[test]
    fn oversized_entries_are_refused() {
        let m = manifest("Mod", "1.0.0", &[]);
        let icon = png(256, 256);
        let huge = vec![b'a'; (MARKDOWN_CAP + 1) as usize];
        let err = contents(&[("manifest.json", m.as_bytes()), ("icon.png", &icon), ("README.md", &huge)]).unwrap_err();
        assert!(err.contains("larger than"), "{err}");
    }

    #[test]
    fn owner_rules() {
        let m = Manifest::parse(manifest("Mod", "1.0.0", &[]).as_bytes()).unwrap();
        assert_eq!(resolve_owner(Some("Team-Mod-1.0.0.zip"), &m, None).unwrap(), "Team");
        assert_eq!(resolve_owner(Some("Team-Mod-1.0.0.ZIP"), &m, Some("Other")).unwrap(), "Team");
        assert_eq!(resolve_owner(Some("mod.zip"), &m, Some("Other")).unwrap(), "Other");
        assert_eq!(resolve_owner(None, &m, Some("Other")).unwrap(), "Other");
        assert!(resolve_owner(Some("mod.zip"), &m, None).unwrap_err().contains("cannot tell the owner"));
        assert!(resolve_owner(Some("Team-Mod-1.0.1.zip"), &m, Some("Other")).unwrap_err().contains("file name says"));
        assert!(resolve_owner(Some("Team-Other-1.0.0.zip"), &m, None).unwrap_err().contains("file name says"));
    }

    #[test]
    fn read_package_file_checks_self_references() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Team-Mod-1.0.0.zip");
        std::fs::write(&path, package_zip("Mod", "1.0.0", &["Team-Mod-0.9.0"])).unwrap();
        assert!(read_package_file(&path, None).unwrap_err().contains("itself"));
        std::fs::write(&path, package_zip("Mod", "1.0.0", &[])).unwrap();
        let file = read_package_file(&path, None).unwrap();
        assert_eq!(file.owner, "Team");
        assert_eq!(file.file_size, std::fs::metadata(&path).unwrap().len());
    }
}
