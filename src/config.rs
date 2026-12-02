use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::manifest::is_name;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub bind_address: String,
    pub port: u16,
    pub public_url: String,
    pub packages_dir: PathBuf,
    pub data_dir: PathBuf,
    pub rescan_interval_secs: u64,
    pub listing_chunk_size: usize,
    pub max_upload_mb: u64,
    pub site_name: String,
    pub signups: Signups,
    /// Sign-in identities (`steam:<id64>`, `discord:<id>`, `github:<id>`, `email:<address>`) that are admins.
    pub admins: Vec<String>,
    pub behind_proxy: bool,
    pub auth: AuthConfig,
    pub email: Option<EmailConfig>,
    pub communities: Vec<CommunityConfig>,
    pub publishers: Vec<Publisher>,
    pub strata: StrataConfig,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            bind_address: "127.0.0.1".into(),
            port: 8080,
            public_url: String::new(),
            packages_dir: "packages".into(),
            data_dir: "data".into(),
            rescan_interval_secs: 30,
            listing_chunk_size: 1000,
            max_upload_mb: 512,
            site_name: "Mod Host".into(),
            signups: Signups::default(),
            admins: Vec::new(),
            behind_proxy: false,
            auth: AuthConfig::default(),
            email: None,
            communities: Vec::new(),
            publishers: Vec::new(),
            strata: StrataConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Signups {
    /// Anyone can create an account; it can upload once an admin approves it.
    #[default]
    Approval,
    /// Only an invite link creates an account.
    Invite,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthConfig {
    pub steam: Option<SteamAuth>,
    pub discord: Option<OAuthApp>,
    pub github: Option<OAuthApp>,
    pub password: Option<PasswordAuth>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteamAuth {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Optional Steam Web API key, used only to show Steam names.
    #[serde(default)]
    pub api_key: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthApp {
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordAuth {
    #[serde(default = "yes")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmailConfig {
    #[serde(default)]
    pub smtp_url: String,
    pub from: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StrataConfig {
    /// `owner/name` of the GitHub repository whose latest release the download button offers.
    pub github_repo: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CommunityConfig {
    pub identifier: String,
    pub name: Option<String>,
    pub discord_url: Option<String>,
    pub wiki_url: Option<String>,
    pub categories: Vec<String>,
    pub default_owner: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publisher {
    pub name: String,
    pub token: String,
    pub owners: Vec<String>,
}

impl Publisher {
    pub fn may_publish(&self, owner: &str) -> bool {
        self.owners.iter().any(|o| o == "*" || o == owner)
    }

    pub fn sole_owner(&self) -> Option<&str> {
        match self.owners.as_slice() {
            [only] if only != "*" => Some(only),
            _ => None,
        }
    }
}

impl Config {
    /// Reads `path` (or `./modhost.toml` when it exists), then applies `MODHOST_*` overrides.
    pub fn load(path: Option<&Path>) -> Result<Config, String> {
        let mut config = match path {
            Some(path) => Self::read(path)?,
            None if Path::new("modhost.toml").exists() => Self::read(Path::new("modhost.toml"))?,
            None => Config::default(),
        };
        config.apply_env()?;
        config.finish()?;
        Ok(config)
    }

    fn read(path: &Path) -> Result<Config, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn apply_env(&mut self) -> Result<(), String> {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        if let Some(v) = var("MODHOST_BIND_ADDRESS") {
            self.bind_address = v;
        }
        if let Some(v) = var("MODHOST_PORT") {
            self.port = v.parse().map_err(|_| format!("MODHOST_PORT is not a port number: {v}"))?;
        }
        if let Some(v) = var("MODHOST_PUBLIC_URL") {
            self.public_url = v;
        }
        if let Some(v) = var("MODHOST_PACKAGES_DIR") {
            self.packages_dir = v.into();
        }
        if let Some(v) = var("MODHOST_DATA_DIR") {
            self.data_dir = v.into();
        }
        // Secrets, so a container can keep them out of the mounted config file. They fill in sections the config has.
        if let (Some(v), Some(steam)) = (var("MODHOST_STEAM_API_KEY"), self.auth.steam.as_mut()) {
            steam.api_key = v;
        }
        if let (Some(v), Some(app)) = (var("MODHOST_DISCORD_CLIENT_SECRET"), self.auth.discord.as_mut()) {
            app.client_secret = v;
        }
        if let (Some(v), Some(app)) = (var("MODHOST_GITHUB_CLIENT_SECRET"), self.auth.github.as_mut()) {
            app.client_secret = v;
        }
        if let (Some(v), Some(email)) = (var("MODHOST_SMTP_URL"), self.email.as_mut()) {
            email.smtp_url = v;
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        if self.public_url.is_empty() {
            self.public_url = format!("http://localhost:{}", self.port);
        }
        self.public_url = self.public_url.trim_end_matches('/').to_string();
        if !is_http_url(&self.public_url) {
            return Err(format!("public_url must start with http:// or https://, got {}", self.public_url));
        }
        if self.listing_chunk_size == 0 || self.rescan_interval_secs == 0 || self.max_upload_mb == 0 {
            return Err("listing_chunk_size, rescan_interval_secs and max_upload_mb must be above 0".into());
        }
        let mut ids = HashSet::new();
        for c in &self.communities {
            if !is_community_id(&c.identifier) {
                return Err(format!("community identifier {:?} may only use a-z, 0-9 and -", c.identifier));
            }
            if !ids.insert(c.identifier.as_str()) {
                return Err(format!("community {} is configured twice", c.identifier));
            }
            if let Some(owner) = &c.default_owner
                && !is_name(owner)
            {
                return Err(format!("default_owner {owner:?} may only use letters, digits and _"));
            }
        }
        let mut tokens = HashSet::new();
        for p in &self.publishers {
            if p.token.len() < 16 {
                return Err(format!("publisher {}: token must be at least 16 characters", p.name));
            }
            if !tokens.insert(p.token.as_str()) {
                return Err(format!("publisher {}: token is used twice", p.name));
            }
            if p.owners.is_empty() || p.owners.iter().any(|o| o != "*" && !is_name(o)) {
                return Err(format!("publisher {}: owners must be team names or \"*\"", p.name));
            }
        }
        if let Some(repo) = &self.strata.github_repo
            && !is_github_repo(repo)
        {
            return Err(format!("[strata] github_repo must look like owner/name, got {repo:?}"));
        }
        self.finish_auth()
    }

    fn finish_auth(&mut self) -> Result<(), String> {
        let auth = &mut self.auth;
        if auth.steam.as_ref().is_some_and(|s| !s.enabled) {
            auth.steam = None;
        }
        for (name, app) in [("discord", &mut auth.discord), ("github", &mut auth.github)] {
            if app.as_ref().is_some_and(|a| !a.enabled) {
                *app = None;
            }
            if let Some(app) = app
                && (app.client_id.is_empty() || app.client_secret.is_empty())
            {
                return Err(format!("[auth.{name}] needs client_id and client_secret"));
            }
        }
        if auth.password.as_ref().is_some_and(|p| !p.enabled) {
            auth.password = None;
        }
        if let Some(email) = &self.email
            && (email.smtp_url.is_empty() || email.from.is_empty())
        {
            return Err("[email] needs smtp_url and from".into());
        }
        if auth.password.is_some() && self.email.is_none() {
            return Err("[auth.password] needs an [email] section, so forgotten passwords can be reset by email".into());
        }
        for admin in &mut self.admins {
            let Some((provider, id)) = admin.split_once(':') else {
                return Err(format!(
                    "admin {admin:?} must look like steam:<id>, discord:<id>, github:<id> or email:<address>"
                ));
            };
            if !matches!(provider, "steam" | "discord" | "github" | "email") || id.trim().is_empty() {
                return Err(format!(
                    "admin {admin:?} must look like steam:<id>, discord:<id>, github:<id> or email:<address>"
                ));
            }
            if provider == "email" {
                *admin = admin.to_lowercase();
            }
        }
        Ok(())
    }

    /// Whether anyone can sign in at all; without a method the site has no accounts.
    pub fn sign_in_enabled(&self) -> bool {
        let a = &self.auth;
        a.steam.is_some() || a.discord.is_some() || a.github.is_some() || a.password.is_some()
    }

    pub fn community(&self, id: &str) -> Option<&CommunityConfig> {
        self.communities.iter().find(|c| c.identifier == id)
    }

    pub fn publisher(&self, token: &str) -> Option<&Publisher> {
        self.publishers.iter().find(|p| constant_time_eq(p.token.as_bytes(), token.as_bytes()))
    }
}

pub fn is_community_id(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_github_repo(s: &str) -> bool {
    let part = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    s.split_once('/').is_some_and(|(owner, name)| part(owner) && part(name) && name != "." && name != "..")
}

pub fn is_http_url(s: &str) -> bool {
    let rest = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://"));
    rest.is_some_and(|r| !r.is_empty() && !r.starts_with('/') && !r.chars().any(char::is_whitespace))
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_fill_public_url() {
        let mut c = Config::default();
        c.finish().unwrap();
        assert_eq!(c.public_url, "http://localhost:8080");
    }

    #[test]
    fn rejects_bad_settings() {
        let parse = |text: &str| -> Result<Config, String> {
            let mut c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
            c.finish().map(|_| c)
        };
        assert!(parse("public_url = \"ftp://x\"").is_err());
        assert!(parse("[[communities]]\nidentifier = \"Valheim\"").is_err());
        assert!(parse("[[publishers]]\nname = \"a\"\ntoken = \"short\"\nowners = [\"A\"]").is_err());
        assert!(parse("unknown_key = 1").is_err());
        let ok = parse(
            "public_url = \"https://mods.example.com/\"\n[[communities]]\nidentifier = \"valheim\"\ndefault_owner = \"Me\"\n\
             [[publishers]]\nname = \"ci\"\ntoken = \"0123456789abcdef\"\nowners = [\"Me\"]",
        )
        .unwrap();
        assert_eq!(ok.public_url, "https://mods.example.com");
        assert_eq!(ok.publisher("0123456789abcdef").unwrap().sole_owner(), Some("Me"));
        assert!(ok.publisher("0123456789abcdeX").is_none());
        assert!(parse("[strata]\ngithub_repo = \"Owner/Strata\"").is_ok());
        assert!(parse("[strata]\ngithub_repo = \"Strata\"").is_err());
        assert!(parse("[strata]\ngithub_repo = \"Owner/../x\"").is_err());
    }

    #[test]
    fn auth_settings() {
        let parse = |text: &str| -> Result<Config, String> {
            let mut c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
            c.finish().map(|_| c)
        };
        let off = parse("").unwrap();
        assert!(!off.sign_in_enabled());
        assert_eq!(off.signups, Signups::Approval);

        let on = parse(
            r#"
            signups = "invite"
            admins = ["steam:76561198000000000", "email:Me@Example.com"]
            [auth.steam]
            [auth.github]
            client_id = "id"
            client_secret = "secret"
            [auth.discord]
            enabled = false
            [auth.password]
            [email]
            smtp_url = "smtp://localhost:1025"
            from = "Mods <mods@example.com>"
            "#,
        )
        .unwrap();
        assert!(on.sign_in_enabled());
        assert_eq!(on.signups, Signups::Invite);
        assert!(on.auth.steam.is_some() && on.auth.github.is_some() && on.auth.password.is_some());
        assert!(on.auth.discord.is_none(), "a disabled section is dropped");
        assert_eq!(on.admins[1], "email:me@example.com");

        assert!(parse("[auth.password]").unwrap_err().contains("[email]"));
        assert!(parse("[auth.github]\nclient_id = \"id\"").unwrap_err().contains("client_secret"));
        assert!(parse("[email]\nfrom = \"a@b.c\"").unwrap_err().contains("smtp_url"));
        assert!(parse("admins = [\"76561198000000000\"]").is_err());
        assert!(parse("admins = [\"twitter:me\"]").is_err());
        assert!(parse("signups = \"open\"").is_err());
    }
}
