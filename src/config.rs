use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer};

use crate::manifest::is_name;
use crate::modpacks::Kind;

pub const DOCS_URL: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/blob/master/docs/api.md");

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
    pub upload_part_mb: u64,
    pub site_name: String,
    /// Where the site's API documentation link points; empty hides the link.
    pub docs_url: String,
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
            upload_part_mb: 32,
            site_name: "Strata Mod Host".into(),
            docs_url: DOCS_URL.into(),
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
    #[serde(deserialize_with = "listed")]
    pub steam: Option<SteamAuth>,
    #[serde(deserialize_with = "listed")]
    pub discord: Option<OAuthApp>,
    #[serde(deserialize_with = "listed")]
    pub github: Option<OAuthApp>,
    #[serde(deserialize_with = "listed")]
    pub password: Option<PasswordAuth>,
}

/// A method listed with nothing under it (`steam:`) is null in YAML, which `Option` reads as absent; listing it turns it on.
fn listed<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(d: D) -> Result<Option<T>, D::Error> {
    Ok(Some(Option::<T>::deserialize(d)?.unwrap_or_default()))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SteamAuth {
    pub enabled: bool,
    /// Optional Steam Web API key, used only to show Steam names.
    pub api_key: String,
}

impl Default for SteamAuth {
    fn default() -> Self {
        SteamAuth { enabled: true, api_key: String::new() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OAuthApp {
    pub enabled: bool,
    pub client_id: String,
    pub client_secret: String,
}

impl Default for OAuthApp {
    fn default() -> Self {
        OAuthApp { enabled: true, client_id: String::new(), client_secret: String::new() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PasswordAuth {
    pub enabled: bool,
}

impl Default for PasswordAuth {
    fn default() -> Self {
        PasswordAuth { enabled: true }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmailConfig {
    #[serde(default)]
    pub smtp_url: String,
    pub from: String,
}

pub const STRATA_REPO: &str = "MidnightsFX/Strata-ModManager";

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StrataConfig {
    /// `owner/name` of the GitHub repository whose latest release the download button offers; `null` in the config
    /// turns the lookups off.
    pub github_repo: Option<String>,
}

impl Default for StrataConfig {
    fn default() -> Self {
        Self { github_repo: Some(STRATA_REPO.into()) }
    }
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
    /// Where the game art comes from; known games need none.
    pub steam_app_id: Option<u32>,
    /// Whether the community serves packages; defaults to whether its folder exists.
    pub packages: Option<bool>,
    /// Whether Strata follows this community's modpacks, which format 2 and the subscribe button need.
    pub strata_modpacks: Option<bool>,
    pub mod_kinds: Option<Vec<Kind>>,
    /// Folders, relative to the profile and ending in `/`, whose settings files modpacks may share.
    pub config_dirs: Option<Vec<String>>,
    /// The game's name in Nexus Mods addresses (`nexusmods.com/{domain}/mods/{id}`).
    pub nexus_domain: Option<String>,
}

/// A game Strata follows modpacks for. Its community takes these defaults; config entries override them.
pub struct StrataGame {
    pub id: &'static str,
    pub name: &'static str,
    pub steam_app_id: Option<u32>,
    pub mod_kinds: &'static [Kind],
    pub config_dirs: &'static [&'static str],
    pub nexus_domain: Option<&'static str>,
    /// Whether Strata also installs packages from mod servers for this game, which the add-source button offers.
    pub installs_packages: bool,
}

pub const STRATA_GAMES: &[StrataGame] = &[
    StrataGame {
        id: "valheim",
        name: "Valheim",
        steam_app_id: Some(892970),
        mod_kinds: &[Kind::Thunderstore, Kind::Hexium, Kind::Nexus, Kind::Custom],
        config_dirs: &["BepInEx/config/"],
        nexus_domain: Some("valheim"),
        installs_packages: true,
    },
    StrataGame {
        id: "conan-exiles",
        name: "Conan Exiles",
        steam_app_id: Some(440900),
        mod_kinds: &[Kind::Workshop],
        config_dirs: &["server/"],
        nexus_domain: Some("conanexiles"),
        installs_packages: false,
    },
    StrataGame {
        id: "rimworld",
        name: "RimWorld",
        steam_app_id: Some(294100),
        mod_kinds: &[Kind::Workshop, Kind::Official],
        config_dirs: &["Config/"],
        nexus_domain: Some("rimworld"),
        installs_packages: false,
    },
    StrataGame {
        id: "minecraft",
        name: "Minecraft",
        steam_app_id: None,
        mod_kinds: &[Kind::Modrinth, Kind::Curseforge],
        config_dirs: &["config/"],
        nexus_domain: None,
        installs_packages: false,
    },
    StrataGame {
        id: "v-rising",
        name: "V Rising",
        steam_app_id: Some(1604030),
        mod_kinds: &[Kind::Thunderstore, Kind::Nexus, Kind::Custom],
        config_dirs: &["BepInEx/config/"],
        nexus_domain: Some("vrising"),
        installs_packages: true,
    },
    StrataGame {
        id: "hades-ii",
        name: "Hades II",
        steam_app_id: Some(1145350),
        mod_kinds: &[Kind::Thunderstore, Kind::Custom],
        config_dirs: &["ReturnOfModding/config/"],
        nexus_domain: None,
        installs_packages: true,
    },
    StrataGame {
        id: "skyrim",
        name: "Skyrim",
        steam_app_id: Some(72850),
        mod_kinds: &[Kind::Nexus],
        config_dirs: &["profile/"],
        nexus_domain: Some("skyrim"),
        installs_packages: false,
    },
    StrataGame {
        id: "skyrim-special-edition",
        name: "Skyrim Special Edition",
        steam_app_id: Some(489830),
        mod_kinds: &[Kind::Nexus],
        config_dirs: &["profile/"],
        nexus_domain: Some("skyrimspecialedition"),
        installs_packages: false,
    },
    StrataGame {
        id: "grounded-2",
        name: "Grounded 2",
        steam_app_id: Some(2661300),
        mod_kinds: &[Kind::Nexus],
        config_dirs: &["profile/"],
        nexus_domain: Some("grounded2"),
        installs_packages: false,
    },
];

pub fn strata_game(id: &str) -> Option<&'static StrataGame> {
    STRATA_GAMES.iter().find(|g| g.id == id)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publisher {
    pub name: String,
    pub token: String,
    pub owners: Vec<String>,
}

impl Publisher {
    pub fn any_owner(&self) -> bool {
        self.owners.iter().any(|o| o == "*")
    }

    pub fn may_publish(&self, owner: &str) -> bool {
        self.any_owner() || self.owners.iter().any(|o| o == owner)
    }

    pub fn sole_owner(&self) -> Option<&str> {
        match self.owners.as_slice() {
            [only] if only != "*" => Some(only),
            _ => None,
        }
    }
}

impl Config {
    /// Reads `path` (or `./strata-mod-host.yaml` when it exists), then applies `STRATA_MOD_HOST_*` overrides.
    pub fn load(path: Option<&Path>) -> Result<Config, String> {
        let mut config = match path {
            Some(path) => Self::read(path)?,
            None if Path::new("strata-mod-host.yaml").exists() => Self::read(Path::new("strata-mod-host.yaml"))?,
            None => {
                // Earlier builds read these. Starting on defaults would quietly drop their communities and tokens.
                if let Some(old) = ["modhost.yaml", "modhost.toml"].into_iter().find(|f| Path::new(f).exists()) {
                    return Err(format!("{old} is no longer read: move its settings to strata-mod-host.yaml"));
                }
                Config::default()
            }
        };
        config.apply_env()?;
        config.finish()?;
        Ok(config)
    }

    fn read(path: &Path) -> Result<Config, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn apply_env(&mut self) -> Result<(), String> {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        if let Some(v) = var("STRATA_MOD_HOST_BIND_ADDRESS") {
            self.bind_address = v;
        }
        if let Some(v) = var("STRATA_MOD_HOST_PORT") {
            self.port = v.parse().map_err(|_| format!("STRATA_MOD_HOST_PORT is not a port number: {v}"))?;
        }
        if let Some(v) = var("STRATA_MOD_HOST_PUBLIC_URL") {
            self.public_url = v;
        }
        if let Some(v) = var("STRATA_MOD_HOST_PACKAGES_DIR") {
            self.packages_dir = v.into();
        }
        if let Some(v) = var("STRATA_MOD_HOST_DATA_DIR") {
            self.data_dir = v.into();
        }
        // Secrets, so a container can keep them out of the mounted config file. They fill in sections the config has.
        if let (Some(v), Some(steam)) = (var("STRATA_MOD_HOST_STEAM_API_KEY"), self.auth.steam.as_mut()) {
            steam.api_key = v;
        }
        if let (Some(v), Some(app)) = (var("STRATA_MOD_HOST_DISCORD_CLIENT_SECRET"), self.auth.discord.as_mut()) {
            app.client_secret = v;
        }
        if let (Some(v), Some(app)) = (var("STRATA_MOD_HOST_GITHUB_CLIENT_SECRET"), self.auth.github.as_mut()) {
            app.client_secret = v;
        }
        if let (Some(v), Some(email)) = (var("STRATA_MOD_HOST_SMTP_URL"), self.email.as_mut()) {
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
        let sizes =
            [self.listing_chunk_size as u64, self.rescan_interval_secs, self.max_upload_mb, self.upload_part_mb];
        if sizes.contains(&0) {
            return Err(
                "listing_chunk_size, rescan_interval_secs, max_upload_mb and upload_part_mb must be above 0".into()
            );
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
            if c.mod_kinds.as_ref().is_some_and(Vec::is_empty) {
                return Err(format!("community {}: mod_kinds needs at least one kind", c.identifier));
            }
            if let Some(dirs) = &c.config_dirs
                && (dirs.is_empty() || !dirs.iter().all(|d| is_config_dir(d)))
            {
                return Err(format!(
                    "community {}: config_dirs are relative folders with `/`, each ending in `/`",
                    c.identifier
                ));
            }
            if let Some(domain) = &c.nexus_domain
                && !((1..=64).contains(&domain.len())
                    && domain.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
            {
                return Err(format!("community {}: nexus_domain may only use a-z and 0-9", c.identifier));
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
        if !self.docs_url.is_empty() && !is_http_url(&self.docs_url) {
            return Err(format!("docs_url must be empty or start with http:// or https://, got {}", self.docs_url));
        }
        if let Some(repo) = &self.strata.github_repo
            && !is_github_repo(repo)
        {
            return Err(format!("strata.github_repo must look like owner/name, got {repo:?}"));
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
                return Err(format!("auth.{name} needs client_id and client_secret"));
            }
        }
        if auth.password.as_ref().is_some_and(|p| !p.enabled) {
            auth.password = None;
        }
        if let Some(email) = &self.email
            && (email.smtp_url.is_empty() || email.from.is_empty())
        {
            return Err("email needs smtp_url and from".into());
        }
        if auth.password.is_some() && self.email.is_none() {
            return Err("auth.password needs an email section, so forgotten passwords can be reset by email".into());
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

/// A file with nothing but comments is null in YAML, which means every default.
fn parse(text: &str) -> Result<Config, serde_yaml_ng::Error> {
    Ok(serde_yaml_ng::from_str::<Option<Config>>(text)?.unwrap_or_default())
}

fn is_config_dir(s: &str) -> bool {
    let Some(folder) = s.strip_suffix('/') else { return false };
    s.len() <= 200
        && !s.chars().any(|c| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        && folder.split('/').all(|part| !part.is_empty() && part != "." && part != ".." && !part.ends_with([' ', '.']))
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

    fn check(text: &str) -> Result<Config, String> {
        let mut c = parse(text).map_err(|e| e.to_string())?;
        c.finish().map(|_| c)
    }

    #[test]
    fn defaults_fill_public_url() {
        let mut c = Config::default();
        c.finish().unwrap();
        assert_eq!(c.public_url, "http://localhost:8080");
        assert_eq!(check("# every setting commented out").unwrap().port, 8080);
    }

    #[test]
    fn example_configs_load() {
        for file in [
            "strata-mod-host.example.yaml",
            "examples/compose/strata-mod-host.yaml",
            "examples/home-server/strata-mod-host.yaml",
        ] {
            let text = std::fs::read_to_string(file).unwrap();
            check(&text).unwrap_or_else(|e| panic!("{file}: {e}"));
        }
    }

    #[test]
    fn rejects_bad_settings() {
        assert!(check("public_url: ftp://x").is_err());
        assert!(check("communities: [{ identifier: Valheim }]").is_err());
        assert!(check("publishers: [{ name: a, token: short, owners: [A] }]").is_err());
        assert!(check("unknown_key: 1").is_err());
        let ok = check(
            r#"
            public_url: https://mods.example.com/
            communities:
              - identifier: valheim
                default_owner: Me
            publishers:
              - name: ci
                token: "0123456789abcdef"
                owners: [Me]
            "#,
        )
        .unwrap();
        assert_eq!(ok.public_url, "https://mods.example.com");
        assert_eq!(ok.publisher("0123456789abcdef").unwrap().sole_owner(), Some("Me"));
        assert!(ok.publisher("0123456789abcdeX").is_none());
        assert_eq!(check("").unwrap().strata.github_repo.as_deref(), Some(STRATA_REPO));
        assert_eq!(check("strata: {}").unwrap().strata.github_repo.as_deref(), Some(STRATA_REPO));
        assert_eq!(check("strata: { github_repo: null }").unwrap().strata.github_repo, None);
        assert!(check("strata: { github_repo: Owner/Strata }").is_ok());
        assert!(check("strata: { github_repo: Strata }").is_err());
        assert!(check("strata: { github_repo: Owner/../x }").is_err());
        assert_eq!(check("").unwrap().docs_url, DOCS_URL);
        assert_eq!(check("docs_url: ''").unwrap().docs_url, "");
        assert!(check("docs_url: docs/api.md").is_err());
    }

    #[test]
    fn community_modpack_settings() {
        let ok = check(
            "communities: [{ identifier: g, packages: false, strata_modpacks: true, mod_kinds: [workshop, modrinth], config_dirs: [Saved/Config/, mods/], nexus_domain: mygame }]",
        )
        .unwrap();
        let g = ok.community("g").unwrap();
        assert_eq!(g.mod_kinds, Some(vec![Kind::Workshop, Kind::Modrinth]));
        assert_eq!((g.packages, g.strata_modpacks), (Some(false), Some(true)));
        for bad in [
            "mod_kinds: []",
            "mod_kinds: [steam]",
            "config_dirs: []",
            "config_dirs: [config]",
            "config_dirs: [/etc/]",
            "config_dirs: [a/../b/]",
            "config_dirs: ['C:/x/']",
            "nexus_domain: My Game",
            "nexus_domain: my-game",
        ] {
            assert!(check(&format!("communities: [{{ identifier: g, {bad} }}]")).is_err(), "{bad}");
        }
        for game in STRATA_GAMES {
            assert!(game.config_dirs.iter().all(|d| is_config_dir(d)), "{}", game.id);
        }
    }

    #[test]
    fn auth_settings() {
        let off = check("").unwrap();
        assert!(!off.sign_in_enabled());
        assert_eq!(off.signups, Signups::Approval);

        let on = check(
            r#"
            signups: invite
            admins: ["steam:76561198000000000", "email:Me@Example.com"]
            auth:
              steam:
              github:
                client_id: id
                client_secret: secret
              discord:
                enabled: false
              password:
            email:
              smtp_url: smtp://localhost:1025
              from: Mods <mods@example.com>
            "#,
        )
        .unwrap();
        assert!(on.sign_in_enabled());
        assert_eq!(on.signups, Signups::Invite);
        assert!(on.auth.steam.is_some() && on.auth.github.is_some() && on.auth.password.is_some());
        assert!(on.auth.discord.is_none(), "a disabled method is dropped");
        assert_eq!(on.admins[1], "email:me@example.com");

        assert!(check("auth: { password: }").unwrap_err().contains("email"));
        assert!(check("auth: { github: { client_id: id } }").unwrap_err().contains("client_secret"));
        assert!(check("email: { from: a@b.c }").unwrap_err().contains("smtp_url"));
        assert!(check(r#"admins: ["76561198000000000"]"#).is_err());
        assert!(check(r#"admins: ["twitter:me"]"#).is_err());
        assert!(check("signups: open").is_err());
    }
}
