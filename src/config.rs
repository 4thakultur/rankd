// SPDX-License-Identifier: AGPL-3.0-only
//! Configuration loaded from environment variables.

use std::net::SocketAddr;
use std::path::PathBuf;

use ipnet::IpNet;
use url::Url;

pub const DEFAULT_SOURCE_URL: &str = "https://github.com/4thakultur/rankd";
const MIN_SECRET_LEN: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{0} is required")]
    Missing(&'static str),
    #[error("RANKD_SECRET_KEY must be at least {MIN_SECRET_LEN} bytes (generate one with `openssl rand -base64 48`)")]
    SecretTooShort,
    #[error("invalid value for {name}: {reason}")]
    Invalid { name: &'static str, reason: String },
}

#[derive(Clone)]
pub struct SeerrConfig {
    /// Address Rankd calls (can be internal, e.g. `http://seerr:5055`).
    pub url: Url,
    pub api_key: String,
}

#[derive(Clone)]
pub struct Config {
    pub secret_key: Vec<u8>,
    pub public_url: Url,
    pub bind_addr: SocketAddr,
    pub database_url: String,
    pub data_dir: PathBuf,
    pub tmdb_api_key: String,
    pub tmdb_region: String,
    pub tmdb_language: String,
    pub tmdb_base_url: Url,
    pub tmdb_image_base_url: Url,
    pub mdblist_api_key: Option<String>,
    pub mdblist_base_url: Url,
    pub mdblist_daily_limit: u32,
    pub allow_signup: bool,
    pub jellyfin_url: Option<Url>,
    /// Seerr / Jellyseerr / Overseerr, for Jellyfin users' media requests.
    pub seerr: Option<SeerrConfig>,
    pub trusted_proxies: Vec<IpNet>,
    pub cookie_secure: bool,
    pub backup_schedule: String,
    pub backup_retention: String,
    pub backup_dir: PathBuf,
    pub source_url: String,
    /// Size cap of the poster cache, in bytes. Oldest files are evicted beyond it.
    pub image_cache_max_bytes: u64,
}

impl std::fmt::Debug for Config {
    // Never print secrets.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("public_url", &self.public_url.as_str())
            .field("bind_addr", &self.bind_addr)
            .field("database_url", &self.database_url)
            .field("tmdb_region", &self.tmdb_region)
            .field("mdblist_enabled", &self.mdblist_api_key.is_some())
            .field("allow_signup", &self.allow_signup)
            .field("jellyfin_url", &self.jellyfin_url.as_ref().map(Url::as_str))
            .field("seerr_url", &self.seerr.as_ref().map(|s| s.url.as_str()))
            .finish_non_exhaustive()
    }
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Build the config from any key lookup (used by tests).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let var = |k: &str| {
            get(k)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };

        let secret = var("RANKD_SECRET_KEY").ok_or(ConfigError::Missing("RANKD_SECRET_KEY"))?;
        if secret.len() < MIN_SECRET_LEN {
            return Err(ConfigError::SecretTooShort);
        }

        let tmdb_api_key = var("TMDB_API_KEY").ok_or(ConfigError::Missing("TMDB_API_KEY"))?;

        let bind_addr = parse(
            "BIND_ADDR",
            var("BIND_ADDR").unwrap_or_else(|| "0.0.0.0:8091".into()),
        )?;
        let public_url = parse_url(
            "PUBLIC_URL",
            &var("PUBLIC_URL").unwrap_or_else(|| "http://localhost:8091".into()),
        )?;
        let database_url = var("DATABASE_URL").unwrap_or_else(|| "sqlite:///data/rankd.db".into());
        let data_dir = PathBuf::from(var("DATA_DIR").unwrap_or_else(|| "/data".into()));

        let trusted_proxies = var("TRUSTED_PROXIES")
            .map(|s| parse_proxies(&s))
            .transpose()?
            .unwrap_or_default();

        let jellyfin_url = var("JELLYFIN_URL")
            .map(|u| parse_url("JELLYFIN_URL", &u))
            .transpose()?;

        let seerr = match (var("SEERR_URL"), var("SEERR_API_KEY")) {
            (None, None) => None,
            (Some(u), Some(api_key)) => Some(SeerrConfig {
                url: parse_url("SEERR_URL", &u)?,
                api_key,
            }),
            (Some(_), None) => return Err(ConfigError::Missing("SEERR_API_KEY")),
            (None, Some(_)) => return Err(ConfigError::Missing("SEERR_URL")),
        };

        Ok(Self {
            secret_key: secret.into_bytes(),
            public_url,
            bind_addr,
            database_url,
            tmdb_api_key,
            tmdb_region: var("TMDB_REGION").unwrap_or_else(|| "FR".into()),
            tmdb_language: var("TMDB_LANGUAGE").unwrap_or_else(|| "fr-FR".into()),
            tmdb_base_url: parse_url(
                "TMDB_BASE_URL",
                &var("TMDB_BASE_URL").unwrap_or_else(|| "https://api.themoviedb.org/3/".into()),
            )?,
            tmdb_image_base_url: parse_url(
                "TMDB_IMAGE_BASE_URL",
                &var("TMDB_IMAGE_BASE_URL").unwrap_or_else(|| "https://image.tmdb.org/t/p/".into()),
            )?,
            mdblist_api_key: var("MDBLIST_API_KEY"),
            mdblist_base_url: parse_url(
                "MDBLIST_BASE_URL",
                &var("MDBLIST_BASE_URL").unwrap_or_else(|| "https://api.mdblist.com/".into()),
            )?,
            mdblist_daily_limit: parse(
                "MDBLIST_DAILY_LIMIT",
                var("MDBLIST_DAILY_LIMIT").unwrap_or_else(|| "1000".into()),
            )?,
            allow_signup: parse_bool("ALLOW_SIGNUP", var("ALLOW_SIGNUP"), false)?,
            jellyfin_url,
            seerr,
            trusted_proxies,
            cookie_secure: parse_bool("COOKIE_SECURE", var("COOKIE_SECURE"), true)?,
            backup_schedule: var("BACKUP_SCHEDULE").unwrap_or_else(|| "daily".into()),
            backup_retention: var("BACKUP_RETENTION").unwrap_or_else(|| "7d,4w".into()),
            backup_dir: var("BACKUP_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| data_dir.join("backups")),
            source_url: var("SOURCE_URL").unwrap_or_else(|| DEFAULT_SOURCE_URL.into()),
            image_cache_max_bytes: parse::<u64>(
                "IMAGE_CACHE_MAX_MB",
                var("IMAGE_CACHE_MAX_MB").unwrap_or_else(|| "2048".into()),
            )?
            .saturating_mul(1024 * 1024),
            data_dir,
        })
    }

    pub fn image_cache_dir(&self) -> PathBuf {
        self.data_dir.join("cache").join("images")
    }
}

fn parse<T: std::str::FromStr>(name: &'static str, v: String) -> Result<T, ConfigError>
where
    T::Err: std::fmt::Display,
{
    v.parse().map_err(|e: T::Err| ConfigError::Invalid {
        name,
        reason: e.to_string(),
    })
}

fn parse_url(name: &'static str, v: &str) -> Result<Url, ConfigError> {
    // A trailing slash makes `Url::join` append instead of replacing the last segment.
    let with_slash = if v.ends_with('/') {
        v.to_owned()
    } else {
        format!("{v}/")
    };
    Url::parse(&with_slash).map_err(|e| ConfigError::Invalid {
        name,
        reason: e.to_string(),
    })
}

fn parse_bool(name: &'static str, v: Option<String>, default: bool) -> Result<bool, ConfigError> {
    match v.as_deref().map(str::to_ascii_lowercase).as_deref() {
        None => Ok(default),
        Some("1" | "true" | "yes" | "on") => Ok(true),
        Some("0" | "false" | "no" | "off") => Ok(false),
        Some(other) => Err(ConfigError::Invalid {
            name,
            reason: format!("expected true/false, got {other:?}"),
        }),
    }
}

fn parse_proxies(s: &str) -> Result<Vec<IpNet>, ConfigError> {
    s.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            p.parse::<IpNet>()
                .or_else(|_| p.parse::<std::net::IpAddr>().map(IpNet::from))
                .map_err(|e| ConfigError::Invalid {
                    name: "TRUSTED_PROXIES",
                    reason: format!("{p}: {e}"),
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn refuses_missing_or_short_secret() {
        assert!(matches!(
            Config::from_lookup(lookup(&[("TMDB_API_KEY", "x")])),
            Err(ConfigError::Missing("RANKD_SECRET_KEY"))
        ));
        assert!(matches!(
            Config::from_lookup(lookup(&[
                ("RANKD_SECRET_KEY", "short"),
                ("TMDB_API_KEY", "x")
            ])),
            Err(ConfigError::SecretTooShort)
        ));
    }

    #[test]
    fn parses_defaults_and_proxies() {
        let cfg = Config::from_lookup(lookup(&[
            ("RANKD_SECRET_KEY", &"k".repeat(40)),
            ("TMDB_API_KEY", "x"),
            ("TRUSTED_PROXIES", "10.0.0.0/8, 192.168.1.1"),
        ]))
        .unwrap();
        assert_eq!(cfg.tmdb_region, "FR");
        assert!(!cfg.allow_signup);
        assert!(cfg.cookie_secure);
        assert_eq!(cfg.trusted_proxies.len(), 2);
        assert!(cfg.mdblist_api_key.is_none());
        assert!(cfg.seerr.is_none());
    }

    #[test]
    fn seerr_needs_url_and_key() {
        let base = [
            ("RANKD_SECRET_KEY", "k".repeat(40)),
            ("TMDB_API_KEY", "x".into()),
        ];
        let with = |extra: &[(&str, &str)]| {
            let mut all: Vec<(&str, &str)> = base.iter().map(|(k, v)| (*k, v.as_str())).collect();
            all.extend_from_slice(extra);
            Config::from_lookup(lookup(&all))
        };
        assert!(matches!(
            with(&[("SEERR_URL", "http://seerr:5055")]),
            Err(ConfigError::Missing("SEERR_API_KEY"))
        ));
        let cfg = with(&[("SEERR_URL", "http://seerr:5055"), ("SEERR_API_KEY", "abc")]).unwrap();
        assert_eq!(cfg.seerr.unwrap().url.as_str(), "http://seerr:5055/");
    }
}
