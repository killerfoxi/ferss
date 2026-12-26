//! Configuration file parsing, XDG path resolution, and layered precedence overrides.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::ParseIntError;
use std::path::PathBuf;
use std::time::Duration;

use ferss_core::{PollerConfig, RetentionPolicy};
use ferss_web::{AuthConfig, ParsePasswordHashError, PasswordHash, WebConfig};
use serde::Deserialize;
use thiserror::Error;

const APP_DIR: &str = "ferss";
const CONFIG_FILENAME: &str = "config.toml";

/// Top-level TOML configuration matching `SPEC.md` §7.2.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    /// HTTP server bind address and port.
    pub server: ServerConfig,
    /// Optional single-user authentication configuration.
    pub auth: AuthFileConfig,
    /// Adaptive feed polling parameters.
    pub poller: PollerFileConfig,
    /// Unread-safe retention pruning policy.
    pub retention: RetentionFileConfig,
    /// Session watermark settings for "New since last visit".
    pub session: SessionFileConfig,
}

/// `[server]` section of `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    /// Interface IP to bind (defaults to loopback `127.0.0.1`).
    pub bind: IpAddr,
    /// TCP port to listen on (defaults to `8080`).
    pub port: u16,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 8080,
        }
    }
}

/// `[auth]` section of `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthFileConfig {
    /// Optional Argon2 PHC password hash enabling login and CSRF protection.
    pub password_hash: Option<PasswordHash>,
}

/// `[poller]` section of `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PollerFileConfig {
    /// Default polling interval in minutes (defaults to `30`).
    pub default_interval_minutes: u64,
    /// Maximum concurrent outbound feed fetches (defaults to `6`).
    pub max_concurrent_fetches: usize,
    /// Per-request HTTP timeout in seconds (defaults to `15`).
    pub request_timeout_seconds: u64,
}

impl Default for PollerFileConfig {
    fn default() -> Self {
        Self {
            default_interval_minutes: 30,
            max_concurrent_fetches: 6,
            request_timeout_seconds: 15,
        }
    }
}

/// `[retention]` section of `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetentionFileConfig {
    /// Prune read entries older than this many days (defaults to `90`).
    pub max_read_age_days: u32,
    /// Retain at most this many read entries per feed (defaults to `500`).
    pub max_read_per_feed: u32,
}

impl Default for RetentionFileConfig {
    fn default() -> Self {
        Self {
            max_read_age_days: 90,
            max_read_per_feed: 500,
        }
    }
}

/// `[session]` section of `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionFileConfig {
    /// Inactivity gap in minutes that advances `last_visit_at` (defaults to `30`).
    pub new_since_gap_minutes: u64,
}

impl Default for SessionFileConfig {
    fn default() -> Self {
        Self {
            new_since_gap_minutes: 30,
        }
    }
}

/// CLI flags overriding environment variables and `config.toml`.
#[derive(Debug, Clone, Default)]
pub struct CliOverrides {
    /// Optional bind IP override (`--bind`).
    pub bind: Option<IpAddr>,
    /// Optional TCP port override (`--port`).
    pub port: Option<u16>,
    /// Optional data directory override (`--data-dir`).
    pub data_dir: Option<PathBuf>,
    /// Optional config file path override (`--config`).
    pub config: Option<PathBuf>,
}

/// Raw `FERSS_*` environment variable overrides.
#[derive(Debug, Clone, Default)]
pub struct EnvOverrides {
    /// `FERSS_BIND`.
    pub bind: Option<String>,
    /// `FERSS_PORT`.
    pub port: Option<String>,
    /// `FERSS_DATA_DIR`.
    pub data_dir: Option<PathBuf>,
    /// `FERSS_CONFIG`.
    pub config: Option<PathBuf>,
    /// `FERSS_PASSWORD_HASH`.
    pub password_hash: Option<String>,
}

impl EnvOverrides {
    /// Reads non-empty `FERSS_*` variables from the process environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            bind: non_empty_env("FERSS_BIND"),
            port: non_empty_env("FERSS_PORT"),
            data_dir: non_empty_env("FERSS_DATA_DIR").map(PathBuf::from),
            config: non_empty_env("FERSS_CONFIG").map(PathBuf::from),
            password_hash: non_empty_env("FERSS_PASSWORD_HASH"),
        }
    }
}

/// Fully resolved configuration and filesystem paths ready for runtime execution.
#[derive(Debug, Clone)]
pub struct ResolvedConfig {
    /// Merged configuration values.
    pub app: AppConfig,
    /// Directory containing `ferss.db` and `fts/`.
    pub data_dir: PathBuf,
}

impl ResolvedConfig {
    /// Returns the `SocketAddr` the HTTP server should bind to.
    #[must_use]
    pub const fn socket_addr(&self) -> SocketAddr {
        SocketAddr::new(self.app.server.bind, self.app.server.port)
    }

    /// Converts poller settings into a [`PollerConfig`].
    #[must_use]
    pub fn poller_config(&self) -> PollerConfig {
        let defaults = PollerConfig::default();
        PollerConfig {
            default_interval: Duration::from_mins(self.app.poller.default_interval_minutes),
            max_concurrent_fetches: self.app.poller.max_concurrent_fetches,
            request_timeout: Duration::from_secs(self.app.poller.request_timeout_seconds),
            max_body_bytes: defaults.max_body_bytes,
            prune_interval: defaults.prune_interval,
        }
    }

    /// Converts retention settings into a [`RetentionPolicy`].
    #[must_use]
    pub const fn retention_policy(&self) -> RetentionPolicy {
        RetentionPolicy {
            max_read_age_days: self.app.retention.max_read_age_days,
            max_read_per_feed: self.app.retention.max_read_per_feed,
        }
    }

    /// Converts session and auth settings into a [`WebConfig`].
    #[must_use]
    pub fn web_config(&self) -> WebConfig {
        let defaults = WebConfig::default();
        WebConfig {
            session_gap: Duration::from_mins(self.app.session.new_since_gap_minutes),
            page_size: defaults.page_size,
            auth: self.app.auth.password_hash.clone().map(AuthConfig::new),
        }
    }

    /// Returns `true` when bound to a non-loopback address without authentication enabled.
    #[must_use]
    pub const fn is_non_loopback_without_auth(&self) -> bool {
        !self.app.server.bind.is_loopback() && self.app.auth.password_hash.is_none()
    }
}

/// Error returned when resolving or parsing configuration.
#[derive(Debug, Error)]
pub enum LoadConfigError {
    /// An explicitly supplied `--config` or `FERSS_CONFIG` file does not exist.
    #[error("config file not found: {}", path.display())]
    ExplicitConfigMissing {
        /// Missing path.
        path: PathBuf,
    },
    /// Reading the config file failed.
    #[error("failed to read config file {}", path.display())]
    ReadFile {
        /// Config path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Parsing TOML failed or contained an invalid field value.
    #[error("invalid TOML in config file {}", path.display())]
    ParseToml {
        /// Config path.
        path: PathBuf,
        /// Underlying TOML decode error.
        #[source]
        source: toml::de::Error,
    },
    /// `FERSS_BIND` was not a valid IP address.
    #[error("invalid FERSS_BIND value '{value}'")]
    InvalidEnvBind {
        /// Invalid raw string.
        value: String,
        /// Underlying parse error.
        #[source]
        source: std::net::AddrParseError,
    },
    /// `FERSS_PORT` was not a valid TCP port number.
    #[error("invalid FERSS_PORT value '{value}'")]
    InvalidEnvPort {
        /// Invalid raw string.
        value: String,
        /// Underlying parse error.
        #[source]
        source: ParseIntError,
    },
    /// `FERSS_PASSWORD_HASH` was not a valid Argon2 PHC hash.
    #[error("invalid FERSS_PASSWORD_HASH: {0}")]
    InvalidEnvPasswordHash(#[from] ParsePasswordHashError),
    /// `poller.default_interval_minutes` must be greater than zero.
    #[error("poller.default_interval_minutes must be at least 1")]
    InvalidPollerInterval,
    /// `poller.max_concurrent_fetches` must be greater than zero.
    #[error("poller.max_concurrent_fetches must be at least 1")]
    InvalidConcurrency,
    /// `poller.request_timeout_seconds` must be greater than zero.
    #[error("poller.request_timeout_seconds must be at least 1")]
    InvalidTimeout,
}

/// Default XDG config and data paths derived from environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XdgPaths {
    /// Default path to `config.toml`.
    pub config_file: PathBuf,
    /// Default data directory for `ferss.db` and `fts/`.
    pub data_dir: PathBuf,
}

/// Resolves XDG default paths from optional environment variable values.
#[must_use]
pub fn resolve_xdg_paths(
    xdg_config_home: Option<&str>,
    xdg_data_home: Option<&str>,
    home: Option<&str>,
) -> XdgPaths {
    let config_base = xdg_config_home
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            home.filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })
        .unwrap_or_else(|| PathBuf::from(".config"));

    let data_base = xdg_data_home
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            home.filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join(".local").join("share"))
        })
        .unwrap_or_else(|| PathBuf::from(".local").join("share"));

    XdgPaths {
        config_file: config_base.join(APP_DIR).join(CONFIG_FILENAME),
        data_dir: data_base.join(APP_DIR),
    }
}

/// Resolves XDG default paths using the live process environment.
#[must_use]
pub fn default_xdg_paths() -> XdgPaths {
    let xdg_config = non_empty_env("XDG_CONFIG_HOME");
    let xdg_data = non_empty_env("XDG_DATA_HOME");
    let home = non_empty_env("HOME");
    resolve_xdg_paths(xdg_config.as_deref(), xdg_data.as_deref(), home.as_deref())
}

/// Loads configuration applying precedence: `cli` > `env` > `config.toml` > defaults.
///
/// # Errors
/// Returns [`LoadConfigError`] if an explicitly specified config file is missing,
/// unreadable, contains invalid TOML, or an override value fails validation.
pub fn load_config(
    cli: &CliOverrides,
    env: &EnvOverrides,
    defaults: &XdgPaths,
) -> Result<ResolvedConfig, LoadConfigError> {
    let explicit_config = cli.config.as_ref().or(env.config.as_ref());
    let config_path = explicit_config
        .cloned()
        .unwrap_or_else(|| defaults.config_file.clone());

    let mut app = match std::fs::read_to_string(&config_path) {
        Ok(raw) => toml::from_str(&raw).map_err(|source| LoadConfigError::ParseToml {
            path: config_path.clone(),
            source,
        })?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if explicit_config.is_some() {
                return Err(LoadConfigError::ExplicitConfigMissing { path: config_path });
            }
            AppConfig::default()
        }
        Err(source) => {
            return Err(LoadConfigError::ReadFile {
                path: config_path,
                source,
            });
        }
    };

    if let Some(raw_bind) = env.bind.as_deref() {
        app.server.bind =
            raw_bind
                .parse::<IpAddr>()
                .map_err(|source| LoadConfigError::InvalidEnvBind {
                    value: raw_bind.to_owned(),
                    source,
                })?;
    }
    if let Some(raw_port) = env.port.as_deref() {
        app.server.port =
            raw_port
                .parse::<u16>()
                .map_err(|source| LoadConfigError::InvalidEnvPort {
                    value: raw_port.to_owned(),
                    source,
                })?;
    }
    if let Some(raw_hash) = env.password_hash.as_deref() {
        app.auth.password_hash = Some(raw_hash.parse::<PasswordHash>()?);
    }

    if let Some(bind) = cli.bind {
        app.server.bind = bind;
    }
    if let Some(port) = cli.port {
        app.server.port = port;
    }

    validate_app_config(&app)?;

    let data_dir = cli
        .data_dir
        .clone()
        .or_else(|| env.data_dir.clone())
        .unwrap_or_else(|| defaults.data_dir.clone());

    Ok(ResolvedConfig { app, data_dir })
}

const fn validate_app_config(app: &AppConfig) -> Result<(), LoadConfigError> {
    if app.poller.default_interval_minutes == 0 {
        return Err(LoadConfigError::InvalidPollerInterval);
    }
    if app.poller.max_concurrent_fetches == 0 {
        return Err(LoadConfigError::InvalidConcurrency);
    }
    if app.poller.request_timeout_seconds == 0 {
        return Err(LoadConfigError::InvalidTimeout);
    }
    Ok(())
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use ferss_web::hash_password;

    use super::*;

    #[test]
    fn xdg_paths_prefer_xdg_vars_then_home_fallback() {
        let custom = resolve_xdg_paths(Some("/tmp/cfg"), Some("/tmp/data"), Some("/home/alice"));
        assert_eq!(
            custom.config_file,
            PathBuf::from("/tmp/cfg/ferss/config.toml")
        );
        assert_eq!(custom.data_dir, PathBuf::from("/tmp/data/ferss"));

        let fallback = resolve_xdg_paths(Some(""), None, Some("/home/alice"));
        assert_eq!(
            fallback.config_file,
            PathBuf::from("/home/alice/.config/ferss/config.toml")
        );
        assert_eq!(
            fallback.data_dir,
            PathBuf::from("/home/alice/.local/share/ferss")
        );
    }

    #[test]
    fn precedence_is_defaults_lt_toml_lt_env_lt_cli() {
        let Ok(tmp) = tempfile::tempdir() else {
            panic!("tempdir should create");
        };
        let defaults = XdgPaths {
            config_file: tmp.path().join("missing-default.toml"),
            data_dir: tmp.path().join("default-data"),
        };

        // Defaults only when config file does not exist.
        let Ok(base) = load_config(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &defaults,
        ) else {
            panic!("defaults should load");
        };
        assert_eq!(base.app.server.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(base.app.server.port, 8080);
        assert_eq!(base.app.poller.default_interval_minutes, 30);
        assert_eq!(base.app.poller.max_concurrent_fetches, 6);
        assert_eq!(base.app.poller.request_timeout_seconds, 15);
        assert_eq!(base.app.retention.max_read_age_days, 90);
        assert_eq!(base.app.retention.max_read_per_feed, 500);
        assert_eq!(base.app.session.new_since_gap_minutes, 30);
        assert_eq!(base.data_dir, defaults.data_dir);
        assert!(!base.is_non_loopback_without_auth());

        let mut exposed = base;
        exposed.app.server.bind = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        assert!(exposed.is_non_loopback_without_auth());

        // Write config.toml overriding defaults.
        let config_path = tmp.path().join("config.toml");
        let Ok(file_hash) = hash_password("file-secret") else {
            panic!("hash should succeed");
        };
        let toml_body = format!(
            r#"
[server]
bind = "0.0.0.0"
port = 9000

[auth]
password_hash = "{file_hash}"

[poller]
default_interval_minutes = 45
max_concurrent_fetches = 4
request_timeout_seconds = 20

[retention]
max_read_age_days = 30
max_read_per_feed = 250

[session]
new_since_gap_minutes = 15
"#
        );
        if let Err(err) = std::fs::write(&config_path, toml_body) {
            panic!("write config.toml failed: {err}");
        }

        let defaults_with_file = XdgPaths {
            config_file: config_path.clone(),
            data_dir: tmp.path().join("default-data"),
        };
        let Ok(from_file) = load_config(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &defaults_with_file,
        ) else {
            panic!("config.toml should load");
        };
        assert_eq!(from_file.app.server.bind, IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        assert_eq!(from_file.app.server.port, 9000);
        assert_eq!(from_file.app.poller.default_interval_minutes, 45);
        assert_eq!(from_file.app.retention.max_read_age_days, 30);
        assert_eq!(from_file.app.session.new_since_gap_minutes, 15);
        assert!(!from_file.is_non_loopback_without_auth());

        // Env overrides config.toml.
        let Ok(env_hash) = hash_password("env-secret") else {
            panic!("hash should succeed");
        };
        let env = EnvOverrides {
            bind: Some("::1".to_owned()),
            port: Some("9100".to_owned()),
            data_dir: Some(tmp.path().join("env-data")),
            config: Some(config_path),
            password_hash: Some(env_hash.to_string()),
        };
        let Ok(from_env) = load_config(&CliOverrides::default(), &env, &defaults) else {
            panic!("env overrides should load");
        };
        assert_eq!(from_env.app.server.bind, IpAddr::V6(Ipv6Addr::LOCALHOST));
        assert_eq!(from_env.app.server.port, 9100);
        assert_eq!(from_env.data_dir, tmp.path().join("env-data"));
        assert_eq!(from_env.app.auth.password_hash.as_ref(), Some(&env_hash));

        // CLI overrides env and config.toml.
        let cli = CliOverrides {
            bind: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            port: Some(7777),
            data_dir: Some(tmp.path().join("cli-data")),
            config: None,
        };
        let Ok(from_cli) = load_config(&cli, &env, &defaults) else {
            panic!("cli overrides should load");
        };
        assert_eq!(from_cli.app.server.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(from_cli.app.server.port, 7777);
        assert_eq!(from_cli.data_dir, tmp.path().join("cli-data"));
        assert_eq!(from_cli.app.auth.password_hash.as_ref(), Some(&env_hash));
    }

    #[test]
    fn explicit_missing_config_fails_cleanly() {
        let Ok(tmp) = tempfile::tempdir() else {
            panic!("tempdir should create");
        };
        let defaults = XdgPaths {
            config_file: tmp.path().join("default.toml"),
            data_dir: tmp.path().join("data"),
        };
        let cli = CliOverrides {
            config: Some(tmp.path().join("does-not-exist.toml")),
            ..CliOverrides::default()
        };
        let err = load_config(&cli, &EnvOverrides::default(), &defaults);
        assert!(matches!(
            err,
            Err(LoadConfigError::ExplicitConfigMissing { .. })
        ));
    }
}
