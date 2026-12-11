//! Absolute URLs. Community ids, owners, names and versions are validated to URL-safe characters
//! before they reach these functions, so nothing here escapes.

#[derive(Debug, Clone)]
pub struct Urls {
    base: String,
}

impl Urls {
    pub fn new(base: &str) -> Urls {
        Urls { base: base.trim_end_matches('/').to_string() }
    }

    pub fn home(&self) -> String {
        format!("{}/", self.base)
    }

    /// A page of this site, from its path (`/account/`).
    pub fn path(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// `scheme://host[:port]`, what browsers send as `Origin`.
    pub fn origin(&self) -> &str {
        let after_scheme = self.base.find("://").map_or(0, |i| i + 3);
        match self.base[after_scheme..].find('/') {
            Some(slash) => &self.base[..after_scheme + slash],
            None => &self.base,
        }
    }

    pub fn stylesheet(&self) -> String {
        format!("{}/static/style.css", self.base)
    }

    pub fn community_page(&self, c: &str) -> String {
        format!("{}/c/{c}/", self.base)
    }

    pub fn package_page(&self, c: &str, owner: &str, name: &str) -> String {
        format!("{}/c/{c}/p/{owner}/{name}/", self.base)
    }

    pub fn modpacks_page(&self, c: &str) -> String {
        format!("{}/c/{c}/modpacks/", self.base)
    }

    pub fn modpack_page(&self, c: &str, owner: &str, name: &str) -> String {
        format!("{}/c/{c}/modpacks/{owner}/{name}/", self.base)
    }

    pub fn modpack_api(&self, c: &str, owner: &str, name: &str) -> String {
        format!("{}/modpacks/{owner}/{name}", self.community_api(c))
    }

    /// A stored config file or icon.
    pub fn blob(&self, sha: &str) -> String {
        format!("{}/api/v2/blobs/{sha}", self.base)
    }

    pub fn modpack_revisions(&self, c: &str, owner: &str, name: &str) -> String {
        format!("{}/revisions", self.modpack_api(c, owner, name))
    }

    pub fn listing_index(&self, c: &str) -> String {
        format!("{}/c/{c}/api/v1/package-listing-index/", self.base)
    }

    pub fn listing_chunk(&self, c: &str, hash: &str) -> String {
        format!("{}/c/{c}/api/v1/package-listing-chunk/{hash}/", self.base)
    }

    pub fn v1_packages(&self, c: &str) -> String {
        format!("{}/c/{c}/api/v1/package/", self.base)
    }

    pub fn communities_api(&self) -> String {
        format!("{}/api/v2/communities", self.base)
    }

    pub fn community_api(&self, c: &str) -> String {
        format!("{}/{c}", self.communities_api())
    }

    pub fn packages_api(&self, c: &str) -> String {
        format!("{}/packages", self.community_api(c))
    }

    fn version_api(&self, c: &str, owner: &str, name: &str, version: &str) -> String {
        format!("{}/{owner}/{name}/{version}", self.packages_api(c))
    }

    pub fn download(&self, c: &str, owner: &str, name: &str, version: &str) -> String {
        format!("{}/download", self.version_api(c, owner, name, version))
    }

    pub fn icon(&self, c: &str, owner: &str, name: &str, version: &str) -> String {
        format!("{}/icon", self.version_api(c, owner, name, version))
    }

    pub fn readme(&self, c: &str, owner: &str, name: &str, version: &str) -> String {
        format!("{}/readme", self.version_api(c, owner, name, version))
    }

    pub fn changelog(&self, c: &str, owner: &str, name: &str, version: &str) -> String {
        format!("{}/changelog", self.version_api(c, owner, name, version))
    }
}
