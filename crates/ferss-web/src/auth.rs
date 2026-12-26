//! Optional single-user authentication, Argon2id password hashing, sessions, and CSRF protection.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use argon2::password_hash::phc::PasswordHash as PhcPasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2};
use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use subtle::ConstantTimeEq;
use thiserror::Error;

use crate::WebState;
use crate::templates::percent_encode_query;

/// HTTP cookie name storing the opaque session token.
pub const SESSION_COOKIE_NAME: &str = "ferss_session";
/// HTTP header carrying the per-session CSRF token on state-changing requests.
pub const CSRF_HEADER_NAME: &str = "x-csrf-token";
/// Session lifetime in seconds (30 days).
pub const SESSION_MAX_AGE_SECS: u64 = 30 * 24 * 60 * 60;

const TOKEN_BYTES: usize = 32;
const SESSION_TTL: Duration = Duration::from_secs(SESSION_MAX_AGE_SECS);
const CLEAR_SESSION_COOKIE_VALUE: &str =
    "ferss_session=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0";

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
}

impl fmt::Debug for RequestAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestAuth")
            .field("authenticated", &self.csrf_token.is_some())
            .finish()
    }
}

impl RequestAuth {
    /// Constructs an authenticated request context carrying the session's CSRF token.
    #[must_use]
    pub const fn authenticated(csrf_token: String) -> Self {
        Self {
            csrf_token: Some(csrf_token),
        }
    }

    /// Constructs an unauthenticated request context (used when auth is disabled or on public routes).
    #[must_use]
    pub const fn anonymous() -> Self {
        Self { csrf_token: None }
    }

    /// Returns the active session's CSRF token when authenticated.
    #[must_use]
    pub fn csrf_token(&self) -> Option<&str> {
        self.csrf_token.as_deref()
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

/// Axum middleware enforcing optional session authentication and CSRF checks.
pub async fn require_auth(
    State(state): State<Arc<WebState>>,
    mut req: Request,
    next: Next,
) -> Response {
    if state.config().auth.is_none() {
        req.extensions_mut().insert(RequestAuth::anonymous());
        return next.run(req).await;
    }

    let path = req.uri().path();
    let is_public = matches!(
        path,
        "/login"
            | "/assets/style.css"
            | "/assets/app.js"
            | "/assets/logo.svg"
            | "/assets/favicon.svg"
    );
    let session_csrf = extract_session_cookie(req.headers())
        .and_then(|token| state.sessions().validate_session(token));

    if is_public {
        let auth_ctx = session_csrf.map_or_else(RequestAuth::anonymous, RequestAuth::authenticated);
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

    req.extensions_mut()
        .insert(RequestAuth::authenticated(csrf_token));
    next.run(req).await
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
    fn debug_output_redacts_secrets() {
        let auth = RequestAuth::authenticated("secret-csrf-token".to_owned());
        let auth_dbg = format!("{auth:?}");
        assert!(!auth_dbg.contains("secret-csrf-token"));
        assert!(auth_dbg.contains("authenticated: true"));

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
