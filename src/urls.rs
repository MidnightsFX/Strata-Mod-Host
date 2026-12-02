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

    pub fn stylesheet(&self) -> String {
        format!("{}/static/style.css", self.base)
    }

    pub fn community_page(&self, c: &str) -> String {
        format!("{}/c/{c}/", self.base)
    }

    pub fn package_page(&self, c: &str, owner: &str, name: &str) -> String {
        format!("{}/c/{c}/p/{owner}/{name}/", self.base)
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
