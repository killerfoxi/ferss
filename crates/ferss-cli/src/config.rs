//! Configuration file parsing, XDG path resolution, and layered precedence overrides.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::ParseIntError;
use std::path::PathBuf;
use std::time::Duration;

use ferss_core::{
    DEFAULT_LOCAL_MODEL_ID, LocalDevicePreference, ModelId, ParseUsernameError, PollerConfig,
    RetentionPolicy, Username,
};
#[cfg(any(feature = "local-ml", test))]
use ferss_core::{LocalMlConfig, model_dir_for};
use ferss_web::{
    AuthConfig, AuthMode, IpCidr, ParseIpCidrError, ParsePasswordHashError, ParseProxySecretError,
    ParseProxyUserHeaderError, PasswordHash, ProxyAuthConfig, ProxySecret, WebConfig,
    parse_proxy_user_header,
};
use serde::Deserialize;
use thiserror::Error;

const APP_DIR: &str = "ferss";
const CONFIG_FILENAME: &str = "config.toml";
const DEFAULT_PROXY_USER_HEADER: &str = "Remote-User";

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
    /// Automatic entry triage rules and optional local ML classifier settings.
    pub triage: TriageFileConfig,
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
    /// Optional Argon2 PHC password hash enabling single-user login and CSRF protection.
    pub password_hash: Option<PasswordHash>,
    /// Optional reverse-proxy header authentication enabling isolated multi-user stores.
    pub proxy: ProxyAuthFileConfig,
}

/// `[auth.proxy]` section of `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProxyAuthFileConfig {
    /// Enable trusted reverse-proxy header authentication (defaults to `false`).
    pub enabled: bool,
    /// HTTP header carrying the authenticated username (defaults to `"Remote-User"`).
    pub user_header: String,
    /// Optional shared secret expected in `X-Ferss-Proxy-Secret`.
    pub secret: Option<ProxySecret>,
    /// Optional path to a file containing the shared secret expected in `X-Ferss-Proxy-Secret`.
    pub secret_file: Option<PathBuf>,
    /// Optional TCP peer IP/CIDR allowlist for trusted reverse proxies.
    pub trusted_proxies: Option<Vec<IpCidr>>,
    /// Optional allowlist of usernames permitted to access `ferss`.
    pub allowed_users: Option<Vec<Username>>,
    /// Optional admin username authorized for `/admin`.
    pub admin_user: Option<Username>,
}

impl Default for ProxyAuthFileConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            user_header: DEFAULT_PROXY_USER_HEADER.to_owned(),
            secret: None,
            secret_file: None,
            trusted_proxies: None,
            allowed_users: None,
            admin_user: None,
        }
    }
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

/// `[triage]` section of `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TriageFileConfig {
    /// Enables optional Tier 1 local ML triage (defaults to `true`).
    ///
    /// Deterministic Tier 0 rules remain active whenever rules exist.
    pub enabled: bool,
    /// Optional embedded Tier 1 local ML semantic classifier configuration.
    pub local: LocalTriageFileConfig,
}

impl Default for TriageFileConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            local: LocalTriageFileConfig::default(),
        }
    }
}

/// `[triage.local]` section of `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LocalTriageFileConfig {
    /// Enable the embedded Tier 1 local zero-shot NLI classifier (defaults to `false`).
    pub enabled: bool,
    /// Preferred compute backend: `"auto"`, `"cpu"`, or `"gpu"` (defaults to `"auto"`).
    pub device: LocalDevicePreference,
    /// Hugging Face model repository identifier (`<org>/<name>`).
    pub model: ModelId,
    /// Idle seconds before unloading cached model weights (`0` disables unloading; defaults to `300`).
    pub idle_unload_seconds: u64,
}

impl Default for LocalTriageFileConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            device: LocalDevicePreference::Auto,
            // DEFAULT_LOCAL_MODEL_ID is a compile-time valid `<org>/<name>` constant.
            model: ModelId::parse(DEFAULT_LOCAL_MODEL_ID).unwrap_or_else(|err| {
                panic!("DEFAULT_LOCAL_MODEL_ID constant must be a valid ModelId: {err}")
            }),
            idle_unload_seconds: 300,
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
    /// `FERSS_PROXY_ENABLED`.
    pub proxy_enabled: Option<String>,
    /// `FERSS_PROXY_SECRET`.
    pub proxy_secret: Option<String>,
    /// `FERSS_PROXY_SECRET_FILE`.
    pub proxy_secret_file: Option<PathBuf>,
    /// `FERSS_TRUSTED_PROXIES` (comma-separated list of IPs/CIDRs).
    pub trusted_proxies: Option<String>,
    /// `FERSS_ADMIN_USER`.
    pub admin_user: Option<String>,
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
            proxy_enabled: non_empty_env("FERSS_PROXY_ENABLED"),
            proxy_secret: non_empty_env("FERSS_PROXY_SECRET"),
            proxy_secret_file: non_empty_env("FERSS_PROXY_SECRET_FILE").map(PathBuf::from),
            trusted_proxies: non_empty_env("FERSS_TRUSTED_PROXIES"),
            admin_user: non_empty_env("FERSS_ADMIN_USER"),
        }
    }
}

/// Fully resolved configuration and filesystem paths ready for runtime execution.
#[derive(Debug, Clone)]
pub struct ResolvedConfig {
    /// Merged configuration values.
    pub app: AppConfig,
    /// Validated authentication mode derived from `[auth]`, `[auth.proxy]`, and env overrides.
    pub auth_mode: AuthMode,
    /// Directory containing `ferss.db`/`fts/` (single-user) or `users/` (multi-user proxy mode).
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
            auth: self.auth_mode.clone(),
        }
    }

    /// Returns the directory containing downloaded local ML models (`<data_dir>/models`).
    #[must_use]
    pub fn models_dir(&self) -> PathBuf {
        self.data_dir.join("models")
    }

    /// Converts `[triage.local]` settings into a [`LocalMlConfig`].
    #[cfg(any(feature = "local-ml", test))]
    #[must_use]
    pub fn local_ml_config(&self) -> LocalMlConfig {
        let local = &self.app.triage.local;
        let idle_unload =
            (local.idle_unload_seconds > 0).then(|| Duration::from_secs(local.idle_unload_seconds));
        LocalMlConfig {
            model: local.model.clone(),
            model_dir: model_dir_for(&self.data_dir, &local.model),
            device: local.device,
            idle_unload,
        }
    }

    /// Returns a startup warning message when bound to a non-loopback address without full
    /// authentication protection.
    #[must_use]
    pub const fn non_loopback_auth_warning(&self) -> Option<&'static str> {
        if self.app.server.bind.is_loopback() {
            return None;
        }
        match &self.auth_mode {
            AuthMode::None => Some(
                "binding to a non-loopback address without authentication enabled; run `ferss hash-password` and set `[auth] password_hash`, or enable `[auth.proxy]` in config.toml",
            ),
            AuthMode::TrustedProxy(proxy)
                if proxy.secret.is_none() && proxy.trusted_proxies.is_none() =>
            {
                Some(
                    "binding to a non-loopback address with `[auth.proxy]` enabled and neither `trusted_proxies` nor `secret`/`secret_file` configured; set `[auth.proxy] trusted_proxies`, `secret`, or `secret_file` to prevent header spoofing",
                )
            }
            AuthMode::Password(_) | AuthMode::TrustedProxy(_) => None,
        }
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
    /// Both single-user password auth and reverse-proxy auth were enabled simultaneously.
    #[error(
        "conflicting auth modes: cannot enable both `[auth] password_hash` and `[auth.proxy] enabled = true`"
    )]
    ConflictingAuthModes,
    /// `FERSS_PROXY_ENABLED` was not a recognized boolean string.
    #[error(
        "invalid FERSS_PROXY_ENABLED value '{value}'; expected true/false, 1/0, yes/no, or on/off"
    )]
    InvalidEnvProxyEnabled {
        /// Invalid raw string.
        value: String,
    },
    /// `FERSS_PROXY_SECRET` failed validation.
    #[error("invalid FERSS_PROXY_SECRET: {0}")]
    InvalidEnvProxySecret(#[from] ParseProxySecretError),
    /// Both `secret` and `secret_file` were specified at the same configuration layer.
    #[error("conflicting proxy secret config: cannot set both `secret` and `secret_file`")]
    ConflictingProxySecret,
    /// Reading the configured proxy secret file failed.
    #[error("failed to read proxy secret file {}", path.display())]
    ReadProxySecretFile {
        /// Secret file path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Contents of the configured proxy secret file failed [`ProxySecret`] validation.
    #[error("invalid proxy secret in file {}", path.display())]
    InvalidProxySecretFile {
        /// Secret file path.
        path: PathBuf,
        /// Underlying secret validation error.
        #[source]
        source: ParseProxySecretError,
    },
    /// An entry in `FERSS_TRUSTED_PROXIES` failed IP/CIDR parsing.
    #[error("invalid FERSS_TRUSTED_PROXIES entry '{value}'")]
    InvalidEnvTrustedProxies {
        /// Invalid raw entry.
        value: String,
        /// Underlying CIDR parse error.
        #[source]
        source: ParseIpCidrError,
    },
    /// `trusted_proxies` was explicitly configured as an empty list.
    #[error("auth.proxy.trusted_proxies must contain at least one IP address or CIDR range")]
    EmptyTrustedProxies,
    /// `FERSS_ADMIN_USER` failed username validation.
    #[error("invalid FERSS_ADMIN_USER: {0}")]
    InvalidEnvAdminUser(#[from] ParseUsernameError),
    /// `auth.proxy.user_header` was not a valid HTTP header name.
    #[error(transparent)]
    InvalidProxyUserHeader(#[from] ParseProxyUserHeaderError),
    /// `auth.proxy.admin_user` is absent from `auth.proxy.allowed_users`.
    #[error("auth.proxy.admin_user '{admin}' must be included in auth.proxy.allowed_users")]
    AdminNotInAllowedUsers {
        /// Configured admin username.
        admin: Username,
    },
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
    if app.auth.proxy.secret.is_some() && app.auth.proxy.secret_file.is_some() {
        return Err(LoadConfigError::ConflictingProxySecret);
    }
    if env.proxy_secret.is_some() && env.proxy_secret_file.is_some() {
        return Err(LoadConfigError::ConflictingProxySecret);
    }

    if let Some(raw_enabled) = env.proxy_enabled.as_deref() {
        app.auth.proxy.enabled = parse_env_bool(raw_enabled)?;
    }
    if let Some(raw_secret) = env.proxy_secret.as_deref() {
        app.auth.proxy.secret = Some(raw_secret.parse::<ProxySecret>()?);
        app.auth.proxy.secret_file = None;
    }
    if let Some(secret_file) = &env.proxy_secret_file {
        app.auth.proxy.secret = None;
        app.auth.proxy.secret_file = Some(secret_file.clone());
    }
    if let Some(raw_proxies) = env.trusted_proxies.as_deref() {
        app.auth.proxy.trusted_proxies = Some(parse_env_trusted_proxies(raw_proxies)?);
    }
    if let Some(raw_admin) = env.admin_user.as_deref() {
        app.auth.proxy.admin_user = Some(Username::parse(raw_admin)?);
    }

    if let Some(bind) = cli.bind {
        app.server.bind = bind;
    }
    if let Some(port) = cli.port {
        app.server.port = port;
    }

    validate_app_config(&app)?;
    let auth_mode = resolve_auth_mode(&app.auth)?;

    let data_dir = cli
        .data_dir
        .clone()
        .or_else(|| env.data_dir.clone())
        .unwrap_or_else(|| defaults.data_dir.clone());

    Ok(ResolvedConfig {
        app,
        auth_mode,
        data_dir,
    })
}

fn resolve_auth_mode(auth: &AuthFileConfig) -> Result<AuthMode, LoadConfigError> {
    if auth.proxy.enabled && auth.password_hash.is_some() {
        return Err(LoadConfigError::ConflictingAuthModes);
    }
    if auth.proxy.enabled {
        let user_header = parse_proxy_user_header(&auth.proxy.user_header)?;
        let secret = match (&auth.proxy.secret, &auth.proxy.secret_file) {
            (Some(_), Some(_)) => return Err(LoadConfigError::ConflictingProxySecret),
            (Some(secret), None) => Some(secret.clone()),
            (None, Some(path)) => Some(read_proxy_secret_file(path)?),
            (None, None) => None,
        };
        if auth
            .proxy
            .trusted_proxies
            .as_ref()
            .is_some_and(Vec::is_empty)
        {
            return Err(LoadConfigError::EmptyTrustedProxies);
        }
        let allowed_users = auth
            .proxy
            .allowed_users
            .as_ref()
            .map(|list| list.iter().cloned().collect::<BTreeSet<_>>());
        if let Some(allowed) = &allowed_users
            && let Some(admin) = &auth.proxy.admin_user
            && !allowed.contains(admin)
        {
            return Err(LoadConfigError::AdminNotInAllowedUsers {
                admin: admin.clone(),
            });
        }
        return Ok(AuthMode::TrustedProxy(ProxyAuthConfig {
            user_header,
            secret,
            trusted_proxies: auth.proxy.trusted_proxies.clone(),
            allowed_users,
            admin_user: auth.proxy.admin_user.clone(),
        }));
    }
    Ok(auth.password_hash.clone().map_or(AuthMode::None, |hash| {
        AuthMode::Password(AuthConfig::new(hash))
    }))
}

fn read_proxy_secret_file(path: &std::path::Path) -> Result<ProxySecret, LoadConfigError> {
    let raw =
        std::fs::read_to_string(path).map_err(|source| LoadConfigError::ReadProxySecretFile {
            path: path.to_path_buf(),
            source,
        })?;
    ProxySecret::parse(raw.trim()).map_err(|source| LoadConfigError::InvalidProxySecretFile {
        path: path.to_path_buf(),
        source,
    })
}

fn parse_env_trusted_proxies(raw: &str) -> Result<Vec<IpCidr>, LoadConfigError> {
    let entries: Vec<IpCidr> = raw
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            entry
                .parse::<IpCidr>()
                .map_err(|source| LoadConfigError::InvalidEnvTrustedProxies {
                    value: entry.to_owned(),
                    source,
                })
        })
        .collect::<Result<_, _>>()?;
    if entries.is_empty() {
        return Err(LoadConfigError::EmptyTrustedProxies);
    }
    Ok(entries)
}

fn parse_env_bool(raw: &str) -> Result<bool, LoadConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(LoadConfigError::InvalidEnvProxyEnabled {
            value: raw.to_owned(),
        }),
    }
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
        assert!(base.non_loopback_auth_warning().is_none());

        let mut exposed = base;
        exposed.app.server.bind = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        assert!(exposed.non_loopback_auth_warning().is_some());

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
        assert!(from_file.non_loopback_auth_warning().is_none());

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
            ..EnvOverrides::default()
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
    fn proxy_auth_toml_env_and_validation() {
        let Ok(tmp) = tempfile::tempdir() else {
            panic!("tempdir should create");
        };
        let config_path = tmp.path().join("proxy.toml");
        let toml_body = r#"
[server]
bind = "0.0.0.0"
port = 8080

[auth.proxy]
enabled = true
user_header = "X-Forwarded-User"
allowed_users = ["alice", "bob"]
admin_user = "alice"
"#;
        if let Err(err) = std::fs::write(&config_path, toml_body) {
            panic!("write proxy.toml failed: {err}");
        }
        let defaults = XdgPaths {
            config_file: config_path,
            data_dir: tmp.path().join("data"),
        };

        // Without secret on non-loopback, warning is emitted.
        let Ok(no_secret) = load_config(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &defaults,
        ) else {
            panic!("proxy config without secret should load");
        };
        assert!(no_secret.non_loopback_auth_warning().is_some());
        let AuthMode::TrustedProxy(ref proxy) = no_secret.auth_mode else {
            panic!("expected AuthMode::TrustedProxy");
        };
        assert_eq!(proxy.user_header.as_str(), "x-forwarded-user");
        assert!(proxy.secret.is_none());
        assert_eq!(
            proxy.admin_user.as_ref().map(Username::as_str),
            Some("alice")
        );
        assert!(
            proxy
                .allowed_users
                .as_ref()
                .is_some_and(|set| set.len() == 2)
        );

        // Providing secret via env suppresses the non-loopback warning.
        let env = EnvOverrides {
            proxy_secret: Some("super-secret-token".to_owned()),
            admin_user: Some("bob".to_owned()),
            ..EnvOverrides::default()
        };
        let Ok(with_secret) = load_config(&CliOverrides::default(), &env, &defaults) else {
            panic!("proxy config with env secret should load");
        };
        assert!(with_secret.non_loopback_auth_warning().is_none());
        if let AuthMode::TrustedProxy(proxy_cfg) = with_secret.auth_mode {
            assert!(
                proxy_cfg
                    .secret
                    .as_ref()
                    .is_some_and(|s| s.matches("super-secret-token"))
            );
            assert_eq!(
                proxy_cfg.admin_user.as_ref().map(Username::as_str),
                Some("bob")
            );
        } else {
            panic!("expected AuthMode::TrustedProxy");
        }

        // Setting FERSS_PASSWORD_HASH alongside proxy.enabled fails with ConflictingAuthModes.
        let Ok(hash) = hash_password("conflict") else {
            panic!("hash should succeed");
        };
        let conflict_env = EnvOverrides {
            password_hash: Some(hash.to_string()),
            ..EnvOverrides::default()
        };
        assert!(matches!(
            load_config(&CliOverrides::default(), &conflict_env, &defaults),
            Err(LoadConfigError::ConflictingAuthModes)
        ));

        // Admin user outside allowed_users fails cleanly.
        let bad_admin_env = EnvOverrides {
            admin_user: Some("charlie".to_owned()),
            ..EnvOverrides::default()
        };
        assert!(matches!(
            load_config(&CliOverrides::default(), &bad_admin_env, &defaults),
            Err(LoadConfigError::AdminNotInAllowedUsers { .. })
        ));

        // Env can enable proxy mode even without config.toml.
        let empty_defaults = XdgPaths {
            config_file: tmp.path().join("absent.toml"),
            data_dir: tmp.path().join("data2"),
        };
        let enable_env = EnvOverrides {
            proxy_enabled: Some("true".to_owned()),
            proxy_secret: Some("env-proxy-secret".to_owned()),
            ..EnvOverrides::default()
        };
        let Ok(from_env_only) = load_config(&CliOverrides::default(), &enable_env, &empty_defaults)
        else {
            panic!("env-only proxy config should load");
        };
        assert!(matches!(from_env_only.auth_mode, AuthMode::TrustedProxy(_)));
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

    #[test]
    fn trusted_proxies_toml_env_and_empty_rejection() {
        let Ok(tmp) = tempfile::tempdir() else {
            panic!("tempdir should create");
        };
        let config_path = tmp.path().join("trusted.toml");
        let toml_body = r#"
[server]
bind = "0.0.0.0"

[auth.proxy]
enabled = true
trusted_proxies = ["10.0.0.2", "10.0.1.0/24", "fd00::/8"]
"#;
        if let Err(err) = std::fs::write(&config_path, toml_body) {
            panic!("write trusted.toml failed: {err}");
        }
        let defaults = XdgPaths {
            config_file: config_path,
            data_dir: tmp.path().join("data"),
        };

        // trusted_proxies silences the non-loopback warning even without a shared secret.
        let Ok(resolved) = load_config(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &defaults,
        ) else {
            panic!("trusted_proxies config should load");
        };
        assert!(resolved.non_loopback_auth_warning().is_none());
        let AuthMode::TrustedProxy(proxy) = resolved.auth_mode else {
            panic!("expected AuthMode::TrustedProxy");
        };
        assert!(proxy.secret.is_none());
        let Some(cidrs) = proxy.trusted_proxies else {
            panic!("expected trusted_proxies");
        };
        assert_eq!(cidrs.len(), 3);
        assert_eq!(cidrs[0].to_string(), "10.0.0.2/32");
        assert_eq!(cidrs[1].to_string(), "10.0.1.0/24");
        assert_eq!(cidrs[2].to_string(), "fd00::/8");

        // FERSS_TRUSTED_PROXIES overrides TOML and trims whitespace.
        let env = EnvOverrides {
            trusted_proxies: Some(" 192.168.10.1 , ::1 ".to_owned()),
            ..EnvOverrides::default()
        };
        let Ok(from_env) = load_config(&CliOverrides::default(), &env, &defaults) else {
            panic!("FERSS_TRUSTED_PROXIES should load");
        };
        let AuthMode::TrustedProxy(proxy) = from_env.auth_mode else {
            panic!("expected AuthMode::TrustedProxy");
        };
        let Some(env_cidrs) = proxy.trusted_proxies else {
            panic!("expected trusted_proxies from env");
        };
        assert_eq!(env_cidrs.len(), 2);
        assert_eq!(env_cidrs[0].to_string(), "192.168.10.1/32");
        assert_eq!(env_cidrs[1].to_string(), "::1/128");

        // Empty or invalid FERSS_TRUSTED_PROXIES fails with typed errors.
        let empty_env = EnvOverrides {
            trusted_proxies: Some(" , ".to_owned()),
            ..EnvOverrides::default()
        };
        assert!(matches!(
            load_config(&CliOverrides::default(), &empty_env, &defaults),
            Err(LoadConfigError::EmptyTrustedProxies)
        ));
        let bad_env = EnvOverrides {
            trusted_proxies: Some("10.0.0.1/33".to_owned()),
            ..EnvOverrides::default()
        };
        assert!(matches!(
            load_config(&CliOverrides::default(), &bad_env, &defaults),
            Err(LoadConfigError::InvalidEnvTrustedProxies { .. })
        ));

        // Explicit empty list in TOML fails with EmptyTrustedProxies.
        let empty_toml_path = tmp.path().join("empty-proxies.toml");
        if let Err(err) = std::fs::write(
            &empty_toml_path,
            "[auth.proxy]\nenabled = true\ntrusted_proxies = []\n",
        ) {
            panic!("write empty-proxies.toml failed: {err}");
        }
        let empty_defaults = XdgPaths {
            config_file: empty_toml_path,
            data_dir: tmp.path().join("data2"),
        };
        assert!(matches!(
            load_config(
                &CliOverrides::default(),
                &EnvOverrides::default(),
                &empty_defaults
            ),
            Err(LoadConfigError::EmptyTrustedProxies)
        ));
    }

    #[test]
    fn proxy_secret_file_trims_and_respects_env_overrides() {
        let Ok(tmp) = tempfile::tempdir() else {
            panic!("tempdir should create");
        };
        let secret_path = tmp.path().join("proxy.secret");
        if let Err(err) = std::fs::write(&secret_path, "  file-proxy-secret \r\n") {
            panic!("write proxy.secret failed: {err}");
        }

        // TOML secret_file reads and trims trailing whitespace/newlines.
        let config_path = tmp.path().join("secret-file.toml");
        let toml_body = format!(
            "[server]\nbind = \"0.0.0.0\"\n\n[auth.proxy]\nenabled = true\nsecret_file = \"{}\"\n",
            secret_path.display()
        );
        if let Err(err) = std::fs::write(&config_path, toml_body) {
            panic!("write secret-file.toml failed: {err}");
        }
        let defaults = XdgPaths {
            config_file: config_path,
            data_dir: tmp.path().join("data"),
        };
        let Ok(resolved) = load_config(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &defaults,
        ) else {
            panic!("secret_file config should load");
        };
        assert!(resolved.non_loopback_auth_warning().is_none());
        let AuthMode::TrustedProxy(proxy) = resolved.auth_mode else {
            panic!("expected AuthMode::TrustedProxy");
        };
        assert!(
            proxy
                .secret
                .as_ref()
                .is_some_and(|s| s.matches("file-proxy-secret"))
        );

        // FERSS_PROXY_SECRET overrides TOML secret_file cleanly.
        let env_secret = EnvOverrides {
            proxy_secret: Some("env-wins".to_owned()),
            ..EnvOverrides::default()
        };
        let Ok(override_secret) = load_config(&CliOverrides::default(), &env_secret, &defaults)
        else {
            panic!("FERSS_PROXY_SECRET should override TOML secret_file");
        };
        let AuthMode::TrustedProxy(proxy) = override_secret.auth_mode else {
            panic!("expected AuthMode::TrustedProxy");
        };
        assert!(proxy.secret.as_ref().is_some_and(|s| s.matches("env-wins")));

        // FERSS_PROXY_SECRET_FILE overrides TOML secret cleanly.
        let toml_secret_path = tmp.path().join("inline-secret.toml");
        if let Err(err) = std::fs::write(
            &toml_secret_path,
            "[auth.proxy]\nenabled = true\nsecret = \"inline-secret\"\n",
        ) {
            panic!("write inline-secret.toml failed: {err}");
        }
        let inline_defaults = XdgPaths {
            config_file: toml_secret_path,
            data_dir: tmp.path().join("data2"),
        };
        let env_file = EnvOverrides {
            proxy_secret_file: Some(secret_path),
            ..EnvOverrides::default()
        };
        let Ok(override_file) = load_config(&CliOverrides::default(), &env_file, &inline_defaults)
        else {
            panic!("FERSS_PROXY_SECRET_FILE should override TOML secret");
        };
        let AuthMode::TrustedProxy(proxy) = override_file.auth_mode else {
            panic!("expected AuthMode::TrustedProxy");
        };
        assert!(
            proxy
                .secret
                .as_ref()
                .is_some_and(|s| s.matches("file-proxy-secret"))
        );
    }

    #[test]
    fn proxy_secret_file_rejects_conflicts_and_invalid_files() {
        let Ok(tmp) = tempfile::tempdir() else {
            panic!("tempdir should create");
        };
        let defaults = XdgPaths {
            config_file: tmp.path().join("absent.toml"),
            data_dir: tmp.path().join("data"),
        };

        // Both env vars simultaneously fail with ConflictingProxySecret.
        let both_env = EnvOverrides {
            proxy_enabled: Some("true".to_owned()),
            proxy_secret: Some("a".to_owned()),
            proxy_secret_file: Some(tmp.path().join("unused.secret")),
            ..EnvOverrides::default()
        };
        assert!(matches!(
            load_config(&CliOverrides::default(), &both_env, &defaults),
            Err(LoadConfigError::ConflictingProxySecret)
        ));

        // Both TOML fields simultaneously fail with ConflictingProxySecret.
        let both_toml_path = tmp.path().join("both.toml");
        if let Err(err) = std::fs::write(
            &both_toml_path,
            "[auth.proxy]\nenabled = true\nsecret = \"a\"\nsecret_file = \"/tmp/b\"\n",
        ) {
            panic!("write both.toml failed: {err}");
        }
        let both_defaults = XdgPaths {
            config_file: both_toml_path,
            data_dir: tmp.path().join("data2"),
        };
        assert!(matches!(
            load_config(
                &CliOverrides::default(),
                &EnvOverrides::default(),
                &both_defaults
            ),
            Err(LoadConfigError::ConflictingProxySecret)
        ));

        // Missing or invalid secret_file fails with typed errors.
        let missing_env = EnvOverrides {
            proxy_enabled: Some("true".to_owned()),
            proxy_secret_file: Some(tmp.path().join("missing.secret")),
            ..EnvOverrides::default()
        };
        assert!(matches!(
            load_config(&CliOverrides::default(), &missing_env, &defaults),
            Err(LoadConfigError::ReadProxySecretFile { .. })
        ));

        let empty_secret_path = tmp.path().join("empty.secret");
        if let Err(err) = std::fs::write(&empty_secret_path, "   \n") {
            panic!("write empty.secret failed: {err}");
        }
        let invalid_env = EnvOverrides {
            proxy_enabled: Some("true".to_owned()),
            proxy_secret_file: Some(empty_secret_path),
            ..EnvOverrides::default()
        };
        assert!(matches!(
            load_config(&CliOverrides::default(), &invalid_env, &defaults),
            Err(LoadConfigError::InvalidProxySecretFile { .. })
        ));

        let leaky_secret_path = tmp.path().join("space.secret");
        if let Err(err) = std::fs::write(&leaky_secret_path, "do-not-echo secret\r\n") {
            panic!("write space.secret failed: {err}");
        }
        let leaky_env = EnvOverrides {
            proxy_enabled: Some("true".to_owned()),
            proxy_secret_file: Some(leaky_secret_path),
            ..EnvOverrides::default()
        };
        let Err(err) = load_config(&CliOverrides::default(), &leaky_env, &defaults) else {
            panic!("secret file with spaces should fail");
        };
        assert!(matches!(
            err,
            LoadConfigError::InvalidProxySecretFile { .. }
        ));
        let mut msg = err.to_string();
        if let Some(src) = std::error::Error::source(&err) {
            msg.push_str(&src.to_string());
        }
        assert!(!msg.contains("do-not-echo"));
    }

    #[test]
    fn triage_config_defaults_and_parsing() {
        let Ok(tmp) = tempfile::tempdir() else {
            panic!("tempdir should create");
        };
        let defaults = XdgPaths {
            config_file: tmp.path().join("absent.toml"),
            data_dir: tmp.path().join("data"),
        };

        let Ok(base) = load_config(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &defaults,
        ) else {
            panic!("default triage config should load");
        };
        assert!(base.app.triage.enabled);
        assert!(!base.app.triage.local.enabled);
        assert_eq!(base.app.triage.local.device, LocalDevicePreference::Auto);
        assert_eq!(base.app.triage.local.model.as_str(), DEFAULT_LOCAL_MODEL_ID);
        assert_eq!(base.app.triage.local.idle_unload_seconds, 300);
        assert_eq!(base.models_dir(), tmp.path().join("data").join("models"));
        let ml_cfg = base.local_ml_config();
        assert_eq!(ml_cfg.idle_unload, Some(Duration::from_secs(300)));
        assert_eq!(
            ml_cfg.model_dir,
            tmp.path()
                .join("data")
                .join("models")
                .join("MoritzLaurer--ModernBERT-base-zeroshot-v2.0")
        );

        let custom_toml = tmp.path().join("triage.toml");
        if let Err(err) = std::fs::write(
            &custom_toml,
            r#"
[triage]
enabled = true

[triage.local]
enabled = true
device = "cpu"
model = "example-org/custom-nli"
idle_unload_seconds = 0
"#,
        ) {
            panic!("write triage.toml failed: {err}");
        }
        let custom_defaults = XdgPaths {
            config_file: custom_toml,
            data_dir: tmp.path().join("data"),
        };
        let Ok(custom) = load_config(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &custom_defaults,
        ) else {
            panic!("custom triage config should load");
        };
        assert!(custom.app.triage.enabled);
        assert!(custom.app.triage.local.enabled);
        assert_eq!(custom.app.triage.local.device, LocalDevicePreference::Cpu);
        assert_eq!(
            custom.app.triage.local.model.as_str(),
            "example-org/custom-nli"
        );
        assert_eq!(custom.local_ml_config().idle_unload, None);
    }

    #[test]
    fn triage_config_rejects_invalid_model_and_device() {
        let Ok(tmp) = tempfile::tempdir() else {
            panic!("tempdir should create");
        };
        let bad_model_toml = tmp.path().join("bad-model.toml");
        if let Err(err) = std::fs::write(
            &bad_model_toml,
            "[triage.local]\nenabled = true\nmodel = \"../escape\"\n",
        ) {
            panic!("write bad-model.toml failed: {err}");
        }
        let bad_model_defaults = XdgPaths {
            config_file: bad_model_toml,
            data_dir: tmp.path().join("data"),
        };
        assert!(matches!(
            load_config(
                &CliOverrides::default(),
                &EnvOverrides::default(),
                &bad_model_defaults
            ),
            Err(LoadConfigError::ParseToml { .. })
        ));

        let bad_device_toml = tmp.path().join("bad-device.toml");
        if let Err(err) = std::fs::write(
            &bad_device_toml,
            "[triage.local]\nenabled = true\ndevice = \"tpu\"\n",
        ) {
            panic!("write bad-device.toml failed: {err}");
        }
        let bad_device_defaults = XdgPaths {
            config_file: bad_device_toml,
            data_dir: tmp.path().join("data"),
        };
        assert!(matches!(
            load_config(
                &CliOverrides::default(),
                &EnvOverrides::default(),
                &bad_device_defaults
            ),
            Err(LoadConfigError::ParseToml { .. })
        ));
    }
}
