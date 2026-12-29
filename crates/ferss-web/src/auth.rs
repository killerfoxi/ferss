//! Authentication modes (single-user password or trusted reverse proxy), sessions, and CSRF protection.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::str::FromStr;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use argon2::password_hash::phc::PasswordHash as PhcPasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2};
use axum::Json;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{AsHeaderName, InvalidHeaderName};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use ferss_core::Username;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use subtle::ConstantTimeEq;
use thiserror::Error;

use crate::WebState;
use crate::templates::{layout, percent_encode_query};

/// HTTP cookie name storing the opaque session token.
pub const SESSION_COOKIE_NAME: &str = "ferss_session";
/// HTTP header carrying the per-session CSRF token on state-changing requests.
pub const CSRF_HEADER_NAME: &str = "x-csrf-token";
/// HTTP header carrying the optional shared secret sent by a trusted reverse proxy.
pub const PROXY_SECRET_HEADER_NAME: &str = "x-ferss-proxy-secret";
/// Default HTTP header carrying the proxy-authenticated username.
pub const DEFAULT_PROXY_USER_HEADER: &str = "remote-user";
/// Session lifetime in seconds (30 days).
pub const SESSION_MAX_AGE_SECS: u64 = 30 * 24 * 60 * 60;

const TOKEN_BYTES: usize = 32;
const SESSION_TTL: Duration = Duration::from_secs(SESSION_MAX_AGE_SECS);
const CLEAR_SESSION_COOKIE_VALUE: &str =
    "ferss_session=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0";

/// Error returned when parsing a [`ProxySecret`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseProxySecretError {
    /// Secret was empty.
    #[error("proxy secret cannot be empty")]
    Empty,
    /// Secret contained whitespace, control characters, or non-ASCII bytes.
    #[error("proxy secret must contain only printable non-whitespace ASCII characters")]
    InvalidChar,
}

/// Validated witness type holding a shared secret expected in `X-Ferss-Proxy-Secret`.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct ProxySecret(String);

impl fmt::Debug for ProxySecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProxySecret([redacted])")
    }
}

impl ProxySecret {
    /// Parses a non-empty printable ASCII-graphic proxy shared secret.
    ///
    /// # Errors
    /// Returns [`ParseProxySecretError`] if `raw` is empty or contains whitespace, control
    /// characters, or non-ASCII bytes.
    pub fn parse(raw: &str) -> Result<Self, ParseProxySecretError> {
        if raw.is_empty() {
            return Err(ParseProxySecretError::Empty);
        }
        if !raw.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(ParseProxySecretError::InvalidChar);
        }
        Ok(Self(raw.to_owned()))
    }

    /// Compares `candidate` against this secret in constant time.
    #[must_use]
    pub fn matches(&self, candidate: &str) -> bool {
        constant_time_eq(&self.0, candidate)
    }
}

impl FromStr for ProxySecret {
    type Err = ParseProxySecretError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for ProxySecret {
    type Error = ParseProxySecretError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

/// Error returned when parsing a trusted reverse-proxy user header name.
#[derive(Debug, Error)]
#[error("invalid proxy user header name '{value}'")]
pub struct ParseProxyUserHeaderError {
    /// Invalid header name supplied.
    pub value: String,
    /// Underlying HTTP header validation error.
    #[source]
    pub source: InvalidHeaderName,
}

/// Parses and validates an HTTP header name used to carry the proxy-authenticated username.
///
/// # Errors
/// Returns [`ParseProxyUserHeaderError`] if `raw` is not a valid HTTP header name.
pub fn parse_proxy_user_header(raw: &str) -> Result<HeaderName, ParseProxyUserHeaderError> {
    let trimmed = raw.trim();
    HeaderName::from_str(trimmed).map_err(|source| ParseProxyUserHeaderError {
        value: trimmed.to_owned(),
        source,
    })
}

/// Error returned when parsing an [`IpCidr`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseIpCidrError {
    /// Input was empty or whitespace-only.
    #[error("IP address or CIDR range cannot be empty")]
    Empty,
    /// Address portion failed standard IPv4/IPv6 parsing.
    #[error("invalid IP address '{input}'")]
    InvalidAddress {
        /// Invalid address substring supplied.
        input: String,
        /// Underlying address parse error.
        #[source]
        source: std::net::AddrParseError,
    },
    /// Prefix length portion could not be parsed as a valid non-negative integer.
    #[error("invalid CIDR prefix length '{input}'")]
    InvalidPrefix {
        /// Invalid prefix substring supplied.
        input: String,
    },
    /// Prefix length exceeded the address family's bit width (`32` for IPv4, `128` for IPv6).
    #[error("CIDR prefix length /{prefix} exceeds maximum /{max}")]
    PrefixOutOfRange {
        /// Parsed prefix length.
        prefix: u8,
        /// Maximum valid prefix length (`32` or `128`).
        max: u8,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IpCidrInner {
    V4 { network: u32, prefix_len: u8 },
    V6 { network: u128, prefix_len: u8 },
}

/// Validated IPv4 or IPv6 address or CIDR network range.
///
/// Bare IP addresses normalize to host prefixes (`/32` for IPv4, `/128` for IPv6).
/// IPv4-mapped IPv6 addresses (e.g., `::ffff:10.0.0.2`) are canonicalized so dual-stack
/// sockets match IPv4 rules cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct IpCidr(IpCidrInner);

impl IpCidr {
    /// Parses a bare IPv4/IPv6 address or CIDR range (e.g., `10.0.0.2`, `10.0.0.0/24`, `::1`,
    /// `fd00::/8`).
    ///
    /// # Errors
    /// Returns [`ParseIpCidrError`] if `raw` is empty, has an invalid address, or has a
    /// non-numeric or out-of-range prefix length.
    pub fn parse(raw: &str) -> Result<Self, ParseIpCidrError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ParseIpCidrError::Empty);
        }

        let (addr_str, prefix_str) = match trimmed.split_once('/') {
            Some((addr, prefix)) => (addr, Some(prefix)),
            None => (trimmed, None),
        };

        let addr =
            addr_str
                .parse::<IpAddr>()
                .map_err(|source| ParseIpCidrError::InvalidAddress {
                    input: addr_str.to_owned(),
                    source,
                })?;

        let inner = match addr {
            IpAddr::V4(v4) => {
                let prefix_len = parse_prefix_len(prefix_str, 32)?;
                IpCidrInner::V4 {
                    network: v4.to_bits() & v4_mask(prefix_len),
                    prefix_len,
                }
            }
            IpAddr::V6(v6) => {
                let prefix_len = parse_prefix_len(prefix_str, 128)?;
                match v6.to_ipv4_mapped() {
                    Some(v4) if prefix_len >= 96 => {
                        let v4_prefix = prefix_len - 96;
                        IpCidrInner::V4 {
                            network: v4.to_bits() & v4_mask(v4_prefix),
                            prefix_len: v4_prefix,
                        }
                    }
                    _ => IpCidrInner::V6 {
                        network: v6.to_bits() & v6_mask(prefix_len),
                        prefix_len,
                    },
                }
            }
        };

        Ok(Self(inner))
    }

    /// Returns `true` if `ip` (after canonicalizing IPv4-mapped IPv6 addresses) matches this
    /// address or CIDR range.
    #[must_use]
    pub const fn contains(&self, ip: IpAddr) -> bool {
        match (self.0, ip.to_canonical()) {
            (
                IpCidrInner::V4 {
                    network,
                    prefix_len,
                },
                IpAddr::V4(v4),
            ) => (v4.to_bits() & v4_mask(prefix_len)) == network,
            (
                IpCidrInner::V6 {
                    network,
                    prefix_len,
                },
                IpAddr::V6(v6),
            ) => (v6.to_bits() & v6_mask(prefix_len)) == network,
            (IpCidrInner::V4 { .. }, IpAddr::V6(_)) | (IpCidrInner::V6 { .. }, IpAddr::V4(_)) => {
                false
            }
        }
    }
}

impl fmt::Display for IpCidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            IpCidrInner::V4 {
                network,
                prefix_len,
            } => write!(f, "{}/{prefix_len}", Ipv4Addr::from_bits(network)),
            IpCidrInner::V6 {
                network,
                prefix_len,
            } => write!(f, "{}/{prefix_len}", Ipv6Addr::from_bits(network)),
        }
    }
}

impl FromStr for IpCidr {
    type Err = ParseIpCidrError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for IpCidr {
    type Error = ParseIpCidrError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

const fn v4_mask(prefix_len: u8) -> u32 {
    if prefix_len == 0 {
        0
    } else {
        u32::MAX << (32 - prefix_len)
    }
}

const fn v6_mask(prefix_len: u8) -> u128 {
    if prefix_len == 0 {
        0
    } else {
        u128::MAX << (128 - prefix_len)
    }
}

fn parse_prefix_len(prefix_str: Option<&str>, max: u8) -> Result<u8, ParseIpCidrError> {
    let Some(raw) = prefix_str else {
        return Ok(max);
    };
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ParseIpCidrError::InvalidPrefix {
            input: raw.to_owned(),
        });
    }
    let prefix = raw
        .parse::<u8>()
        .map_err(|_| ParseIpCidrError::InvalidPrefix {
            input: raw.to_owned(),
        })?;
    if prefix > max {
        return Err(ParseIpCidrError::PrefixOutOfRange { prefix, max });
    }
    Ok(prefix)
}

/// Configuration for reverse-proxy header authentication (e.g., Caddy).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyAuthConfig {
    /// HTTP header carrying the authenticated username (e.g., `remote-user`).
    pub user_header: HeaderName,
    /// Optional shared secret expected in `X-Ferss-Proxy-Secret`.
    pub secret: Option<ProxySecret>,
    /// Optional TCP peer IP/CIDR allowlist for trusted reverse proxies.
    pub trusted_proxies: Option<Vec<IpCidr>>,
    /// Optional allowlist of usernames permitted to access `ferss`.
    pub allowed_users: Option<BTreeSet<Username>>,
    /// Optional admin username authorized for the `/admin` dashboard.
    pub admin_user: Option<Username>,
}

/// Authentication strategy controlling access and store routing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AuthMode {
    /// No authentication; single local store.
    #[default]
    None,
    /// Built-in single-user Argon2id password login with session cookies and CSRF tokens.
    Password(AuthConfig),
    /// Reverse-proxy header authentication (e.g., Caddy) with isolated per-user stores.
    TrustedProxy(ProxyAuthConfig),
}

/// Authenticated user identity attached in [`AuthMode::TrustedProxy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedUser {
    /// Normalized authenticated username.
    pub username: Username,
    /// Whether this user is authorized as the instance administrator.
    pub is_admin: bool,
}

/// Error returned when parsing a stored Argon2 PHC [`PasswordHash`].
#[derive(Debug, Error)]
pub enum ParsePasswordHashError {
    /// Input is not a valid PHC-formatted password hash.
    #[error("invalid PHC password hash: {0}")]
    InvalidPhc(String),
    /// PHC hash uses an algorithm other than Argon2 (`argon2id`, `argon2i`, `argon2d`).
    #[error(
        "unsupported password hash algorithm '{algorithm}'; expected argon2id, argon2i, or argon2d"
    )]
    UnsupportedAlgorithm {
        /// Algorithm identifier found in the PHC string.
        algorithm: String,
    },
}

/// Validated witness type holding an Argon2 PHC password hash string.
#[derive(Clone, PartialEq, Eq)]
pub struct PasswordHash(String);

impl fmt::Debug for PasswordHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PasswordHash([redacted])")
    }
}

impl PasswordHash {
    /// Returns the underlying PHC-encoded password hash string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for PasswordHash {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for PasswordHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for PasswordHash {
    type Err = ParsePasswordHashError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        let parsed = PhcPasswordHash::new(trimmed)
            .map_err(|err| ParsePasswordHashError::InvalidPhc(err.to_string()))?;
        let alg = parsed.algorithm.as_str();
        Algorithm::try_from(alg).map_err(|_| ParsePasswordHashError::UnsupportedAlgorithm {
            algorithm: alg.to_owned(),
        })?;
        Ok(Self(trimmed.to_owned()))
    }
}

impl Serialize for PasswordHash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for PasswordHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

/// Error returned when hashing a password via [`hash_password`].
#[derive(Debug, Error)]
pub enum HashPasswordError {
    /// Refused to hash an empty password.
    #[error("password must not be empty")]
    EmptyPassword,
    /// Underlying Argon2id hashing failure.
    #[error("failed to hash password: {0}")]
    Hash(String),
}

/// Hashes a non-empty password using Argon2id with a cryptographically random salt.
///
/// # Errors
/// Returns [`HashPasswordError::EmptyPassword`] if `plain` is empty, or
/// [`HashPasswordError::Hash`] if Argon2id hashing fails.
pub fn hash_password(plain: &str) -> Result<PasswordHash, HashPasswordError> {
    if plain.is_empty() {
        return Err(HashPasswordError::EmptyPassword);
    }
    let encoded = Argon2::default()
        .hash_password(plain.as_bytes())
        .map_err(|err| HashPasswordError::Hash(err.to_string()))?
        .to_string();
    Ok(PasswordHash(encoded))
}

/// Verifies `plain` against a validated Argon2 [`PasswordHash`] in constant time.
#[must_use]
pub fn verify_password(plain: &str, expected: &PasswordHash) -> bool {
    let Ok(parsed) = PhcPasswordHash::new(expected.as_str()) else {
        return false;
    };
    Argon2::default()
        .verify_password(plain.as_bytes(), &parsed)
        .is_ok()
}

/// Single-user authentication configuration stored in [`crate::WebConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthConfig {
    /// Argon2 password hash verified during `POST /login`.
    pub password_hash: PasswordHash,
}

impl AuthConfig {
    /// Constructs a new [`AuthConfig`] for the given validated [`PasswordHash`].
    #[must_use]
    pub const fn new(password_hash: PasswordHash) -> Self {
        Self { password_hash }
    }
}

/// Per-request authentication context inserted into Axum request extensions.
#[derive(Clone, Default)]
pub struct RequestAuth {
    csrf_token: Option<String>,
    user: Option<AuthenticatedUser>,
}

impl fmt::Debug for RequestAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestAuth")
            .field(
                "authenticated",
                &(self.csrf_token.is_some() || self.user.is_some()),
            )
            .field("username", &self.user.as_ref().map(|u| u.username.as_str()))
            .field("is_admin", &self.user.as_ref().is_some_and(|u| u.is_admin))
            .finish()
    }
}

impl RequestAuth {
    /// Constructs an authenticated request context carrying a password-session CSRF token.
    #[must_use]
    pub const fn with_csrf(csrf_token: String) -> Self {
        Self {
            csrf_token: Some(csrf_token),
            user: None,
        }
    }

    /// Constructs an authenticated request context for a trusted reverse-proxy user.
    #[must_use]
    pub const fn with_proxy_user(user: AuthenticatedUser) -> Self {
        Self {
            csrf_token: None,
            user: Some(user),
        }
    }

    /// Constructs an unauthenticated request context (used when auth is disabled or on public routes).
    #[must_use]
    pub const fn unauthenticated() -> Self {
        Self {
            csrf_token: None,
            user: None,
        }
    }

    /// Returns the active session's CSRF token when password auth is active.
    #[must_use]
    pub fn csrf_token(&self) -> Option<&str> {
        self.csrf_token.as_deref()
    }

    /// Returns the authenticated reverse-proxy user when trusted-proxy auth is active.
    #[must_use]
    pub const fn user(&self) -> Option<&AuthenticatedUser> {
        self.user.as_ref()
    }

    /// Returns the authenticated username when trusted-proxy auth is active.
    #[must_use]
    pub fn username(&self) -> Option<&Username> {
        self.user.as_ref().map(|u| &u.username)
    }

    /// Returns `true` when the request belongs to the configured administrator.
    #[must_use]
    pub fn is_admin(&self) -> bool {
        self.user.as_ref().is_some_and(|u| u.is_admin)
    }
}

/// Error returned when creating a new opaque session or CSRF token.
#[derive(Debug, Error)]
#[error("failed to generate cryptographic random token")]
pub struct GenerateTokenError(#[from] getrandom::Error);

#[derive(Clone)]
struct Session {
    csrf_token: String,
    expires_at: Instant,
}

enum SessionLookup {
    Valid(String),
    Expired,
    Missing,
}

/// Thread-safe in-memory session store backing cookie authentication and CSRF checks.
#[derive(Default)]
pub struct SessionStore {
    sessions: RwLock<HashMap<String, Session>>,
}

impl fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let active_sessions = self.sessions.try_read().ok().map(|guard| guard.len());
        f.debug_struct("SessionStore")
            .field("active_sessions", &active_sessions)
            .finish()
    }
}

impl SessionStore {
    /// Creates an empty [`SessionStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Generates and records a new 30-day session, returning `(session_token, csrf_token)`.
    ///
    /// # Errors
    /// Returns [`GenerateTokenError`] if OS cryptographic randomness fails.
    pub fn create_session(&self) -> Result<(String, String), GenerateTokenError> {
        let session_token = random_hex_token()?;
        let csrf_token = random_hex_token()?;
        let now = Instant::now();
        let expires_at = now + SESSION_TTL;

        let mut guard = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, session| session.expires_at > now);
        guard.insert(
            session_token.clone(),
            Session {
                csrf_token: csrf_token.clone(),
                expires_at,
            },
        );
        drop(guard);
        Ok((session_token, csrf_token))
    }

    /// Returns the CSRF token associated with `token` if the session exists and has not expired.
    #[must_use]
    pub fn validate_session(&self, token: &str) -> Option<String> {
        let now = Instant::now();
        let lookup = {
            let guard = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.get(token) {
                Some(session) if session.expires_at > now => {
                    SessionLookup::Valid(session.csrf_token.clone())
                }
                Some(_) => SessionLookup::Expired,
                None => SessionLookup::Missing,
            }
        };

        match lookup {
            SessionLookup::Valid(csrf) => Some(csrf),
            SessionLookup::Expired => {
                let mut guard = self
                    .sessions
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // Re-check expiration under the write lock before removing.
                if guard.get(token).is_some_and(|s| s.expires_at <= now) {
                    guard.remove(token);
                }
                None
            }
            SessionLookup::Missing => None,
        }
    }

    /// Deletes the session identified by `token`, if present.
    pub fn delete_session(&self, token: &str) {
        let mut guard = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(token);
    }

    #[cfg(test)]
    fn active_count(&self) -> usize {
        self.sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    #[cfg(test)]
    fn insert_expired_for_test(&self, token: &str, csrf: &str) {
        let mut guard = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(
            token.to_owned(),
            Session {
                csrf_token: csrf.to_owned(),
                expires_at: Instant::now()
                    .checked_sub(Duration::from_secs(1))
                    .unwrap_or_else(Instant::now),
            },
        );
    }
}

/// Compares two strings in constant time when their lengths match.
#[must_use]
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// Extracts the `ferss_session` cookie value from HTTP request headers, if present.
#[must_use]
pub fn extract_session_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|header_val| header_val.split(';'))
        .map(str::trim)
        .find_map(|pair| {
            pair.strip_prefix(SESSION_COOKIE_NAME)
                .and_then(|rest| rest.strip_prefix('='))
        })
        .filter(|value| !value.is_empty())
}

/// Builds a `Set-Cookie` header value establishing an authenticated session cookie.
#[must_use]
pub fn session_cookie_header(token: &str) -> String {
    format!(
        "{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={SESSION_MAX_AGE_SECS}"
    )
}

/// Returns a `Set-Cookie` header value expiring the session cookie immediately.
#[must_use]
pub const fn clear_session_cookie_header() -> HeaderValue {
    HeaderValue::from_static(CLEAR_SESSION_COOKIE_VALUE)
}

/// Validates a `?next=` redirect target to prevent open redirects and header injection.
///
/// Allows only single-slash relative paths containing printable non-whitespace ASCII
/// characters without backslashes; otherwise returns `"/"`.
#[must_use]
pub fn sanitize_next_url(raw: Option<&str>) -> String {
    raw.map(str::trim)
        .filter(|s| {
            s.starts_with('/')
                && !s.starts_with("//")
                && !s.contains('\\')
                && s.bytes().all(|b| b.is_ascii_graphic())
        })
        .map_or_else(|| "/".to_owned(), str::to_owned)
}

/// Builds a JSON error response for auth/CSRF rejections.
#[must_use]
pub fn json_auth_error(status: StatusCode, message: &'static str) -> Response {
    #[derive(Serialize)]
    struct AuthErrorBody<'a> {
        error: &'a str,
    }

    (status, Json(AuthErrorBody { error: message })).into_response()
}

/// Axum middleware enforcing the active [`AuthMode`] and attaching the per-request store handle.
pub async fn require_auth(
    State(state): State<Arc<WebState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    if is_public_asset(path) {
        return next.run(req).await;
    }

    match &state.config().auth {
        AuthMode::None => {
            let Some(service) = state.single_service() else {
                tracing::error!("WebState misconfigured: AuthMode::None requires a single service");
                return auth_error_response(
                    &req,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal Server Error",
                    "server store is unavailable",
                );
            };
            req.extensions_mut().insert(RequestAuth::unauthenticated());
            req.extensions_mut().insert(Arc::clone(service));
            next.run(req).await
        }
        AuthMode::Password(_) => handle_password_auth(&state, req, next).await,
        AuthMode::TrustedProxy(proxy) => handle_proxy_auth(&state, proxy, req, next).await,
    }
}

fn is_public_asset(path: &str) -> bool {
    matches!(
        path,
        "/assets/style.css"
            | "/assets/app.js"
            | "/assets/logo.svg"
            | "/assets/favicon.svg"
            | "/assets/fonts/ibm-plex-sans-latin.woff2"
            | "/assets/fonts/literata-latin.woff2"
            | "/assets/fonts/ibm-plex-mono-latin-400.woff2"
            | "/assets/fonts/ibm-plex-mono-latin-600.woff2"
    )
}

async fn handle_password_auth(state: &Arc<WebState>, mut req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let session_csrf = extract_session_cookie(req.headers())
        .and_then(|token| state.sessions().validate_session(token));

    if path == "/login" {
        let auth_ctx =
            session_csrf.map_or_else(RequestAuth::unauthenticated, RequestAuth::with_csrf);
        req.extensions_mut().insert(auth_ctx);
        return next.run(req).await;
    }

    let Some(csrf_token) = session_csrf else {
        return unauthenticated_response(&req);
    };

    if is_state_changing(req.method()) && path != "/logout" {
        let header_token = req
            .headers()
            .get(CSRF_HEADER_NAME)
            .and_then(|v| v.to_str().ok());
        let valid = header_token.is_some_and(|provided| constant_time_eq(provided, &csrf_token));
        if !valid {
            return json_auth_error(StatusCode::FORBIDDEN, "invalid or missing CSRF token");
        }
    }

    let Some(service) = state.single_service() else {
        tracing::error!("WebState misconfigured: AuthMode::Password requires a single service");
        return auth_error_response(
            &req,
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
            "server store is unavailable",
        );
    };
    req.extensions_mut()
        .insert(RequestAuth::with_csrf(csrf_token));
    req.extensions_mut().insert(Arc::clone(service));
    next.run(req).await
}

async fn handle_proxy_auth(
    state: &Arc<WebState>,
    proxy: &ProxyAuthConfig,
    mut req: Request,
    next: Next,
) -> Response {
    if let Some(allowed_proxies) = &proxy.trusted_proxies
        && !is_trusted_proxy(
            req.extensions().get::<ConnectInfo<SocketAddr>>(),
            allowed_proxies,
        )
    {
        return auth_error_response(
            &req,
            StatusCode::FORBIDDEN,
            "Forbidden",
            "request did not originate from a trusted proxy",
        );
    }

    let path = req.uri().path();
    if matches!(path, "/login" | "/logout") {
        return auth_error_response(
            &req,
            StatusCode::NOT_FOUND,
            "Not Found",
            "login and logout are disabled in reverse-proxy auth mode",
        );
    }

    let user = match authenticate_proxy_request(req.headers(), proxy) {
        Ok(user) => user,
        Err((status, title, message)) => {
            return auth_error_response(&req, status, title, message);
        }
    };

    if is_state_changing(req.method()) && is_cross_site(req.headers()) {
        return auth_error_response(
            &req,
            StatusCode::FORBIDDEN,
            "Forbidden",
            "cross-site request blocked",
        );
    }

    let service = match state.service_for_user(&user.username).await {
        Ok(svc) => svc,
        Err(err) => {
            tracing::error!(user = %user.username, error = %err, "failed to open user store");
            return auth_error_response(
                &req,
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
                "failed to open user store",
            );
        }
    };

    req.extensions_mut()
        .insert(RequestAuth::with_proxy_user(user));
    req.extensions_mut().insert(service);
    next.run(req).await
}

fn authenticate_proxy_request(
    headers: &HeaderMap,
    proxy: &ProxyAuthConfig,
) -> Result<AuthenticatedUser, (StatusCode, &'static str, &'static str)> {
    if let Some(expected_secret) = &proxy.secret {
        // Non-UTF-8 secret headers fail auth cleanly because valid ProxySecret values are ASCII-graphic.
        match single_header(headers, PROXY_SECRET_HEADER_NAME) {
            SingleHeader::Duplicate => {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    "Unauthorized",
                    "duplicate proxy secret header",
                ));
            }
            SingleHeader::Present(val)
                if val.to_str().is_ok_and(|raw| expected_secret.matches(raw)) => {}
            SingleHeader::Missing | SingleHeader::Present(_) => {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    "Unauthorized",
                    "invalid or missing proxy secret",
                ));
            }
        }
    }

    let raw_user = match single_header(headers, &proxy.user_header) {
        SingleHeader::Missing => {
            return Err((
                StatusCode::UNAUTHORIZED,
                "Unauthorized",
                "missing authenticated user header",
            ));
        }
        SingleHeader::Duplicate => {
            return Err((
                StatusCode::BAD_REQUEST,
                "Bad Request",
                "duplicate authenticated user header",
            ));
        }
        SingleHeader::Present(val) => val.to_str().map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "Bad Request",
                "invalid username header",
            )
        })?,
    };

    let Ok(username) = Username::parse(raw_user) else {
        return Err((
            StatusCode::BAD_REQUEST,
            "Bad Request",
            "invalid username header",
        ));
    };

    if let Some(allowed) = &proxy.allowed_users
        && !allowed.contains(&username)
    {
        return Err((StatusCode::FORBIDDEN, "Forbidden", "user is not authorized"));
    }

    let is_admin = proxy.admin_user.as_ref() == Some(&username);
    Ok(AuthenticatedUser { username, is_admin })
}

enum SingleHeader<'a> {
    Missing,
    Present(&'a HeaderValue),
    Duplicate,
}

fn single_header(headers: &HeaderMap, name: impl AsHeaderName) -> SingleHeader<'_> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (None, _) => SingleHeader::Missing,
        (Some(value), None) => SingleHeader::Present(value),
        (Some(_), Some(_)) => SingleHeader::Duplicate,
    }
}

fn is_trusted_proxy(peer: Option<&ConnectInfo<SocketAddr>>, allowed: &[IpCidr]) -> bool {
    peer.is_some_and(|ConnectInfo(addr)| allowed.iter().any(|cidr| cidr.contains(addr.ip())))
}

fn is_cross_site(headers: &HeaderMap) -> bool {
    headers
        .get_all("sec-fetch-site")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|val| val.trim().eq_ignore_ascii_case("cross-site"))
}

fn auth_error_response(
    req: &Request,
    status: StatusCode,
    title: &'static str,
    message: &'static str,
) -> Response {
    if req.uri().path().starts_with("/api/") {
        return json_auth_error(status, message);
    }
    let html = layout::error_page(status.as_u16(), title, message);
    (status, Html(html.into_string())).into_response()
}

fn unauthenticated_response(req: &Request) -> Response {
    let path = req.uri().path();
    if path.starts_with("/api/") {
        return json_auth_error(StatusCode::UNAUTHORIZED, "authentication required");
    }

    if path == "/logout" {
        return Redirect::to("/login").into_response();
    }

    let target = req
        .uri()
        .path_and_query()
        .map_or("/", axum::http::uri::PathAndQuery::as_str);
    let location = format!("/login?next={}", percent_encode_query(target));
    HeaderValue::from_str(&location).map_or_else(
        |_| Redirect::to("/login").into_response(),
        |value| (StatusCode::SEE_OTHER, [(header::LOCATION, value)]).into_response(),
    )
}

const fn is_state_changing(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PATCH | Method::PUT | Method::DELETE
    )
}

fn random_hex_token() -> Result<String, GenerateTokenError> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut bytes)?;
    let mut out = String::with_capacity(TOKEN_BYTES * 2);
    for byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0F)]));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_and_verify_roundtrip() {
        let hash = hash_password("correct horse battery staple");
        assert!(hash.is_ok());
        if let Ok(hash) = hash {
            assert!(hash.as_str().starts_with("$argon2id$"));
            assert!(verify_password("correct horse battery staple", &hash));
            assert!(!verify_password("wrong password", &hash));
            assert_eq!(format!("{hash:?}"), "PasswordHash([redacted])");
        }
    }

    #[test]
    fn hash_rejects_empty_password() {
        let res = hash_password("");
        assert!(matches!(res, Err(HashPasswordError::EmptyPassword)));
    }

    #[test]
    fn password_hash_rejects_invalid_phc_and_non_argon2() {
        assert!("not-a-hash".parse::<PasswordHash>().is_err());
        assert!(
            "$scrypt$ln=16,r=8,p=1$c2FsdA$aGFzaA"
                .parse::<PasswordHash>()
                .is_err()
        );
    }

    #[test]
    fn sanitize_next_url_blocks_open_redirects_control_chars_and_non_ascii() {
        assert_eq!(
            sanitize_next_url(Some("/stream/all?view=list")),
            "/stream/all?view=list"
        );
        assert_eq!(sanitize_next_url(Some("  /stream/all  ")), "/stream/all");
        assert_eq!(sanitize_next_url(Some("")), "/");
        assert_eq!(sanitize_next_url(Some("   ")), "/");
        assert_eq!(sanitize_next_url(Some("https://evil.example")), "/");
        assert_eq!(sanitize_next_url(Some("//evil.example")), "/");
        assert_eq!(sanitize_next_url(Some("///evil.example")), "/");
        assert_eq!(sanitize_next_url(Some("/\\evil.example")), "/");
        assert_eq!(sanitize_next_url(Some("/\t/evil.example")), "/");
        assert_eq!(sanitize_next_url(Some("/ok\r\nSet-Cookie: bad")), "/");
        assert_eq!(sanitize_next_url(Some("/ok\0bad")), "/");
        assert_eq!(sanitize_next_url(Some("/ok\x7fbad")), "/");
        assert_eq!(sanitize_next_url(Some("/café")), "/");
        assert_eq!(sanitize_next_url(Some("/space path")), "/");
        assert_eq!(sanitize_next_url(None), "/");
    }

    #[test]
    fn ip_cidr_parses_normalizes_and_matches_ipv4_and_ipv6() {
        let Ok(v4_host) = "10.0.0.2".parse::<IpCidr>() else {
            panic!("bare IPv4 should parse");
        };
        assert_eq!(v4_host.to_string(), "10.0.0.2/32");
        let Ok(ip_match) = "10.0.0.2".parse::<IpAddr>() else {
            panic!("IPv4 addr should parse");
        };
        let Ok(ip_mapped) = "::ffff:10.0.0.2".parse::<IpAddr>() else {
            panic!("IPv4-mapped IPv6 addr should parse");
        };
        let Ok(ip_other) = "10.0.0.3".parse::<IpAddr>() else {
            panic!("IPv4 addr should parse");
        };
        let Ok(ip_v6) = "fd00::1".parse::<IpAddr>() else {
            panic!("IPv6 addr should parse");
        };
        assert!(v4_host.contains(ip_match));
        assert!(v4_host.contains(ip_mapped));
        assert!(!v4_host.contains(ip_other));
        assert!(!v4_host.contains(ip_v6));

        let Ok(v4_subnet) = "10.0.0.99/24".parse::<IpCidr>() else {
            panic!("IPv4 CIDR should parse");
        };
        assert_eq!(v4_subnet.to_string(), "10.0.0.0/24");
        assert!(v4_subnet.contains(ip_match));
        assert!(v4_subnet.contains(ip_mapped));

        let Ok(v4_any) = "192.168.1.1/0".parse::<IpCidr>() else {
            panic!("IPv4 /0 should parse");
        };
        assert_eq!(v4_any.to_string(), "0.0.0.0/0");
        assert!(v4_any.contains(ip_other));
        assert!(v4_any.contains(ip_mapped));
        assert!(!v4_any.contains(ip_v6));

        let Ok(mapped_host) = "::ffff:10.0.0.2".parse::<IpCidr>() else {
            panic!("IPv4-mapped IPv6 CIDR should parse");
        };
        assert_eq!(mapped_host, v4_host);

        let Ok(v6_host) = "::1".parse::<IpCidr>() else {
            panic!("bare IPv6 should parse");
        };
        assert_eq!(v6_host.to_string(), "::1/128");
        let Ok(loopback_v6) = "::1".parse::<IpAddr>() else {
            panic!("IPv6 loopback should parse");
        };
        assert!(v6_host.contains(loopback_v6));
        assert!(!v6_host.contains(ip_v6));

        let Ok(v6_subnet) = "fd00:1234::abcd/64".parse::<IpCidr>() else {
            panic!("IPv6 CIDR should parse");
        };
        assert_eq!(v6_subnet.to_string(), "fd00:1234::/64");
        let Ok(v6_in) = "fd00:1234::99".parse::<IpAddr>() else {
            panic!("IPv6 addr should parse");
        };
        let Ok(v6_out) = "fd00:1235::1".parse::<IpAddr>() else {
            panic!("IPv6 addr should parse");
        };
        assert!(v6_subnet.contains(v6_in));
        assert!(!v6_subnet.contains(v6_out));

        let Ok(v6_any) = "fd00::1/0".parse::<IpCidr>() else {
            panic!("IPv6 /0 should parse");
        };
        assert_eq!(v6_any.to_string(), "::/0");
        assert!(v6_any.contains(v6_out));
        assert!(v6_any.contains(loopback_v6));
        assert!(!v6_any.contains(ip_match));
    }

    #[test]
    fn ip_cidr_canonicalizes_ipv4_mapped_ipv6_prefixes() {
        let Ok(mapped_host) = "::ffff:10.0.0.2/128".parse::<IpCidr>() else {
            panic!("IPv4-mapped /128 should parse");
        };
        assert_eq!(mapped_host.to_string(), "10.0.0.2/32");

        let Ok(mapped_subnet) = "::ffff:10.0.0.99/120".parse::<IpCidr>() else {
            panic!("IPv4-mapped /120 should parse");
        };
        assert_eq!(mapped_subnet.to_string(), "10.0.0.0/24");

        let Ok(mapped_any) = "::ffff:0:0/96".parse::<IpCidr>() else {
            panic!("IPv4-mapped /96 should parse");
        };
        assert_eq!(mapped_any.to_string(), "0.0.0.0/0");

        let Ok(ip_v4) = "192.0.2.1".parse::<IpAddr>() else {
            panic!("IPv4 addr should parse");
        };
        let Ok(ip_mapped) = "::ffff:192.0.2.1".parse::<IpAddr>() else {
            panic!("IPv4-mapped IPv6 addr should parse");
        };
        let Ok(ip_v6) = "fd00::1".parse::<IpAddr>() else {
            panic!("IPv6 addr should parse");
        };
        assert!(mapped_any.contains(ip_v4));
        assert!(mapped_any.contains(ip_mapped));
        assert!(!mapped_any.contains(ip_v6));
    }

    #[test]
    fn ip_cidr_rejects_invalid_inputs() {
        assert_eq!("".parse::<IpCidr>(), Err(ParseIpCidrError::Empty));
        assert_eq!("   ".parse::<IpCidr>(), Err(ParseIpCidrError::Empty));
        assert!(matches!(
            "not-an-ip".parse::<IpCidr>(),
            Err(ParseIpCidrError::InvalidAddress { .. })
        ));
        assert!(matches!(
            "10.0.0.1/".parse::<IpCidr>(),
            Err(ParseIpCidrError::InvalidPrefix { .. })
        ));
        assert!(matches!(
            "10.0.0.1/abc".parse::<IpCidr>(),
            Err(ParseIpCidrError::InvalidPrefix { .. })
        ));
        assert!(matches!(
            "10.0.0.1/+24".parse::<IpCidr>(),
            Err(ParseIpCidrError::InvalidPrefix { .. })
        ));
        assert_eq!(
            "10.0.0.1/33".parse::<IpCidr>(),
            Err(ParseIpCidrError::PrefixOutOfRange {
                prefix: 33,
                max: 32
            })
        );
        assert_eq!(
            "fd00::/129".parse::<IpCidr>(),
            Err(ParseIpCidrError::PrefixOutOfRange {
                prefix: 129,
                max: 128
            })
        );
    }

    #[test]
    fn proxy_secret_validation_redaction_and_matching() {
        let Ok(secret) = "s3cr3t-Token_42!".parse::<ProxySecret>() else {
            panic!("valid proxy secret should parse");
        };
        assert_eq!(format!("{secret:?}"), "ProxySecret([redacted])");
        assert!(secret.matches("s3cr3t-Token_42!"));
        assert!(!secret.matches("wrong"));

        assert_eq!("".parse::<ProxySecret>(), Err(ParseProxySecretError::Empty));
        assert_eq!(
            "has space".parse::<ProxySecret>(),
            Err(ParseProxySecretError::InvalidChar)
        );
        assert_eq!(
            " leading".parse::<ProxySecret>(),
            Err(ParseProxySecretError::InvalidChar)
        );
        assert_eq!(
            "café".parse::<ProxySecret>(),
            Err(ParseProxySecretError::InvalidChar)
        );
        assert!(
            !ParseProxySecretError::Empty
                .to_string()
                .contains("s3cr3t-Token_42!")
        );
        assert!(
            !ParseProxySecretError::InvalidChar
                .to_string()
                .contains("has space")
        );
    }

    #[test]
    fn parse_proxy_user_header_trims_and_rejects_invalid() {
        let Ok(header_name) = parse_proxy_user_header("  X-Forwarded-User  ") else {
            panic!("valid header name should parse");
        };
        assert_eq!(header_name.as_str(), "x-forwarded-user");

        assert!(parse_proxy_user_header("").is_err());
        assert!(parse_proxy_user_header("   ").is_err());
        assert!(parse_proxy_user_header("Bad Header").is_err());
        assert!(parse_proxy_user_header("Bad:Header").is_err());
    }

    #[test]
    fn is_cross_site_is_case_insensitive_and_trimmed() {
        let mut headers = HeaderMap::new();
        assert!(!is_cross_site(&headers));

        if let Ok(val) = HeaderValue::from_str("same-origin") {
            headers.append("sec-fetch-site", val);
        }
        assert!(!is_cross_site(&headers));

        if let Ok(val) = HeaderValue::from_str("  Cross-Site ") {
            headers.append("sec-fetch-site", val);
        }
        assert!(is_cross_site(&headers));
    }

    #[test]
    fn debug_output_redacts_secrets() {
        let auth = RequestAuth::with_csrf("secret-csrf-token".to_owned());
        let auth_dbg = format!("{auth:?}");
        assert!(!auth_dbg.contains("secret-csrf-token"));
        assert!(auth_dbg.contains("authenticated: true"));

        let Ok(alice) = Username::parse("alice") else {
            panic!("username should parse");
        };
        let proxy_auth = RequestAuth::with_proxy_user(AuthenticatedUser {
            username: alice,
            is_admin: true,
        });
        let proxy_dbg = format!("{proxy_auth:?}");
        assert!(proxy_dbg.contains("authenticated: true"));
        assert!(proxy_dbg.contains("alice"));
        assert!(proxy_dbg.contains("is_admin: true"));

        let store = SessionStore::new();
        let Ok((sid, csrf)) = store.create_session() else {
            panic!("session creation should succeed");
        };
        let store_dbg = format!("{store:?}");
        assert!(!store_dbg.contains(&sid));
        assert!(!store_dbg.contains(&csrf));
        assert!(store_dbg.contains("active_sessions: Some(1)"));
    }

    #[test]
    fn extract_cookie_finds_session_among_multiple_cookies() {
        let mut headers = HeaderMap::new();
        if let Ok(val) = HeaderValue::from_str("theme=dark; ferss_session=abc123; other=1") {
            headers.insert(header::COOKIE, val);
        }
        assert_eq!(extract_session_cookie(&headers), Some("abc123"));
    }

    #[test]
    fn session_store_lifecycle_and_expiry_cleanup() {
        let store = SessionStore::new();
        let Ok((sid, csrf)) = store.create_session() else {
            panic!("session creation should succeed");
        };
        assert_eq!(sid.len(), 64);
        assert_eq!(csrf.len(), 64);
        assert_eq!(store.validate_session(&sid), Some(csrf));
        store.delete_session(&sid);
        assert_eq!(store.validate_session(&sid), None);
        assert_eq!(store.active_count(), 0);

        // Expired session is evicted on lookup.
        store.insert_expired_for_test("expired-lookup", "csrf-1");
        assert_eq!(store.active_count(), 1);
        assert_eq!(store.validate_session("expired-lookup"), None);
        assert_eq!(store.active_count(), 0);

        // Expired sessions are swept on insert.
        store.insert_expired_for_test("expired-insert", "csrf-2");
        assert_eq!(store.active_count(), 1);
        let Ok((fresh_sid, _)) = store.create_session() else {
            panic!("fresh session creation should succeed");
        };
        assert_eq!(store.active_count(), 1);
        assert!(store.validate_session(&fresh_sid).is_some());
    }
}
