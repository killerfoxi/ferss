//! HTTP client enforcing timeouts, streaming body caps, conditional GET, and redirect tracking.

use std::time::{Duration, SystemTime};

use reqwest::header::{
    ACCEPT, CACHE_CONTROL, ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED, LOCATION,
    RETRY_AFTER,
};
use reqwest::{Client, Response, StatusCode, redirect};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

use crate::domain::{ArticleUrl, FeedUrl, ParseUrlError, UnixMillis};

const FEED_ACCEPT_HEADER: &str = "application/atom+xml, application/rss+xml, application/feed+json, application/json, application/xml, text/xml;q=0.9, */*;q=0.5";
const HTML_ACCEPT_HEADER: &str =
    "text/html, application/xhtml+xml, application/xml;q=0.8, */*;q=0.5";

/// Configuration for [`FeedHttpClient`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedHttpClientConfig {
    /// HTTP `User-Agent` header sent on all requests.
    pub user_agent: String,
    /// Per-request timeout.
    pub timeout: Duration,
    /// Hard upper bound on response body size in bytes.
    pub max_body_bytes: usize,
    /// Maximum number of HTTP redirects to follow per request.
    pub max_redirects: usize,
}

impl Default for FeedHttpClientConfig {
    fn default() -> Self {
        Self {
            user_agent: "ferss/0.1".to_owned(),
            timeout: Duration::from_secs(15),
            max_body_bytes: 10 * 1024 * 1024,
            max_redirects: 10,
        }
    }
}

/// Error returned when constructing a [`FeedHttpClient`].
#[derive(Debug, Error)]
#[error("failed to construct HTTP client")]
pub struct BuildHttpClientError(#[from] reqwest::Error);

/// Successful HTTP `200` feed response payload and caching metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedFeed {
    /// Canonical post-redirect URL if the chain began with `301`/`308` permanent redirects.
    pub permanent_redirect: Option<FeedUrl>,
    /// Final URL that produced the response body.
    pub final_url: FeedUrl,
    /// Response `Content-Type` header, if present.
    pub content_type: Option<String>,
    /// Raw response body bytes (bounded by `max_body_bytes`).
    pub bytes: Vec<u8>,
    /// Response `ETag` validator, if present.
    pub etag: Option<String>,
    /// Response `Last-Modified` validator, if present.
    pub last_modified: Option<String>,
    /// Parsed `Cache-Control: max-age=...` duration, if present.
    pub cache_max_age: Option<Duration>,
    /// Timestamp when the fetch completed.
    pub fetched_at: UnixMillis,
}

impl FetchedFeed {
    /// Returns the permanent redirect target when one occurred, otherwise `final_url`.
    #[must_use]
    pub const fn canonical_url(&self) -> &FeedUrl {
        match &self.permanent_redirect {
            Some(url) => url,
            None => &self.final_url,
        }
    }
}

/// Outcome of fetching a feed URL with optional conditional GET headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedFetchOutcome {
    /// Server returned `304 Not Modified`; body parsing can be skipped.
    NotModified {
        /// Updated `ETag` header, if returned.
        etag: Option<String>,
        /// Updated `Last-Modified` header, if returned.
        last_modified: Option<String>,
        /// Parsed `Cache-Control: max-age=...` duration, if returned.
        cache_max_age: Option<Duration>,
        /// Permanent redirect (`301`/`308`) encountered before `304`, if any.
        permanent_redirect: Option<FeedUrl>,
    },
    /// Server returned a feed body (`2xx`).
    Updated(FetchedFeed),
}

/// Successful HTTP HTML/page fetch payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedPage {
    /// Final post-redirect URL.
    pub final_url: ArticleUrl,
    /// Response `Content-Type` header, if present.
    pub content_type: Option<String>,
    /// Decoded UTF-8 (lossy) page body.
    pub body: String,
    /// Raw response body bytes.
    pub bytes: Vec<u8>,
}

/// Error returned when fetching a feed fails.
#[derive(Debug, Error)]
pub enum FetchFeedError {
    /// HTTP transport or timeout error.
    #[error("HTTP request failed for '{url}': {source}")]
    Request {
        /// URL being fetched.
        url: String,
        /// Underlying `reqwest` error.
        #[source]
        source: reqwest::Error,
    },
    /// Redirect chain exceeded the configured hop limit.
    #[error("too many redirects (>{max_redirects}) fetching '{url}'")]
    TooManyRedirects {
        /// Original URL.
        url: String,
        /// Configured hop limit.
        max_redirects: usize,
    },
    /// Redirect response lacked a valid HTTP/HTTPS `Location` header.
    #[error("invalid redirect location for '{url}': {reason}")]
    InvalidRedirect {
        /// URL that returned the redirect.
        url: String,
        /// Human-readable reason.
        reason: String,
    },
    /// Server returned a non-success HTTP status code.
    #[error("HTTP {status} fetching '{url}'")]
    HttpStatus {
        /// HTTP status code.
        status: StatusCode,
        /// URL that returned the error status.
        url: String,
        /// Parsed `Retry-After` duration for `429`/`5xx` responses, if present.
        retry_after: Option<Duration>,
    },
    /// Response body exceeded the configured hard byte cap.
    #[error("response body from '{url}' exceeded max size of {max_bytes} bytes")]
    BodyTooLarge {
        /// URL being fetched.
        url: String,
        /// Configured maximum size in bytes.
        max_bytes: usize,
    },
}

impl FetchFeedError {
    /// Returns the server's `Retry-After` hint if this error carried one.
    #[must_use]
    pub const fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::HttpStatus { retry_after, .. } => *retry_after,
            Self::Request { .. }
            | Self::TooManyRedirects { .. }
            | Self::InvalidRedirect { .. }
            | Self::BodyTooLarge { .. } => None,
        }
    }
}

/// Error returned when fetching an HTML page fails.
#[derive(Debug, Error)]
pub enum FetchPageError {
    /// HTTP transport or timeout error.
    #[error("HTTP request failed for '{url}': {source}")]
    Request {
        /// URL being fetched.
        url: String,
        /// Underlying `reqwest` error.
        #[source]
        source: reqwest::Error,
    },
    /// Redirect chain exceeded the configured hop limit.
    #[error("too many redirects (>{max_redirects}) fetching '{url}'")]
    TooManyRedirects {
        /// Original URL.
        url: String,
        /// Configured hop limit.
        max_redirects: usize,
    },
    /// Redirect response lacked a valid HTTP/HTTPS `Location` header.
    #[error("invalid redirect location for '{url}': {reason}")]
    InvalidRedirect {
        /// URL that returned the redirect.
        url: String,
        /// Human-readable reason.
        reason: String,
    },
    /// Server returned a non-success HTTP status code.
    #[error("HTTP {status} fetching '{url}'")]
    HttpStatus {
        /// HTTP status code.
        status: StatusCode,
        /// URL that returned the error status.
        url: String,
    },
    /// Response body exceeded the configured hard byte cap.
    #[error("response body from '{url}' exceeded max size of {max_bytes} bytes")]
    BodyTooLarge {
        /// URL being fetched.
        url: String,
        /// Configured maximum size in bytes.
        max_bytes: usize,
    },
}

impl From<ReadBodyError> for FetchFeedError {
    fn from(err: ReadBodyError) -> Self {
        match err {
            ReadBodyError::Request { url, source } => Self::Request { url, source },
            ReadBodyError::TooLarge { url, max_bytes } => Self::BodyTooLarge { url, max_bytes },
        }
    }
}

impl From<ReadBodyError> for FetchPageError {
    fn from(err: ReadBodyError) -> Self {
        match err {
            ReadBodyError::Request { url, source } => Self::Request { url, source },
            ReadBodyError::TooLarge { url, max_bytes } => Self::BodyTooLarge { url, max_bytes },
        }
    }
}

impl From<FetchFeedError> for FetchPageError {
    fn from(err: FetchFeedError) -> Self {
        match err {
            FetchFeedError::Request { url, source } => Self::Request { url, source },
            FetchFeedError::TooManyRedirects { url, max_redirects } => {
                Self::TooManyRedirects { url, max_redirects }
            }
            FetchFeedError::InvalidRedirect { url, reason } => {
                Self::InvalidRedirect { url, reason }
            }
            FetchFeedError::HttpStatus { status, url, .. } => Self::HttpStatus { status, url },
            FetchFeedError::BodyTooLarge { url, max_bytes } => {
                Self::BodyTooLarge { url, max_bytes }
            }
        }
    }
}

struct RedirectResponse {
    response: Response,
    final_url: Url,
    permanent_redirect: Option<FeedUrl>,
}

/// Shared HTTP client for feed polling, discovery, and full-article fetching.
#[derive(Debug, Clone)]
pub struct FeedHttpClient {
    client: Client,
    config: FeedHttpClientConfig,
}

impl FeedHttpClient {
    /// Builds a new [`FeedHttpClient`] with the supplied configuration.
    ///
    /// # Errors
    /// Returns [`BuildHttpClientError`] if the underlying `reqwest` / `rustls` client
    /// cannot be initialized.
    pub fn new(config: FeedHttpClientConfig) -> Result<Self, BuildHttpClientError> {
        let client = Client::builder()
            .user_agent(&config.user_agent)
            .redirect(redirect::Policy::none())
            .build()?;
        Ok(Self { client, config })
    }

    /// Returns the client's active configuration.
    #[must_use]
    pub const fn config(&self) -> &FeedHttpClientConfig {
        &self.config
    }

    /// Fetches a feed with conditional GET headers, tracking permanent redirects.
    ///
    /// # Errors
    /// Returns [`FetchFeedError`] on network failure, timeout, excessive redirects,
    /// non-success status code (with optional `retry_after` on `429`/`5xx`), or body
    /// exceeding `max_body_bytes`.
    pub async fn fetch_feed(
        &self,
        url: &FeedUrl,
        etag: Option<&str>,
        last_modified: Option<&str>,
    ) -> Result<FeedFetchOutcome, FetchFeedError> {
        self.fetch_feed_inner(url, etag, last_modified, self.config.timeout)
            .await
    }

    /// Fetches a feed using a custom per-request timeout (useful for short discovery probes).
    ///
    /// # Errors
    /// Returns [`FetchFeedError`] on transport, redirect, status, or body-size failures.
    pub async fn fetch_feed_with_timeout(
        &self,
        url: &FeedUrl,
        timeout: Duration,
    ) -> Result<FeedFetchOutcome, FetchFeedError> {
        self.fetch_feed_inner(url, None, None, timeout).await
    }

    async fn fetch_feed_inner(
        &self,
        url: &FeedUrl,
        etag: Option<&str>,
        last_modified: Option<&str>,
        timeout: Duration,
    ) -> Result<FeedFetchOutcome, FetchFeedError> {
        let outcome = self
            .send_following_redirects(
                url.as_url(),
                FEED_ACCEPT_HEADER,
                etag,
                last_modified,
                timeout,
            )
            .await?;

        let status = outcome.response.status();
        let headers = outcome.response.headers();
        let next_etag = header_string(headers, ETAG);
        let next_last_modified = header_string(headers, LAST_MODIFIED);
        let cache_max_age = parse_cache_max_age(headers);

        if status == StatusCode::NOT_MODIFIED {
            return Ok(FeedFetchOutcome::NotModified {
                etag: next_etag,
                last_modified: next_last_modified,
                cache_max_age,
                permanent_redirect: outcome.permanent_redirect,
            });
        }

        if !status.is_success() {
            let retry_after = if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
            {
                parse_retry_after(headers, SystemTime::now())
            } else {
                None
            };
            return Err(FetchFeedError::HttpStatus {
                status,
                url: outcome.final_url.to_string(),
                retry_after,
            });
        }

        let content_type = header_string(headers, reqwest::header::CONTENT_TYPE);
        let final_url_str = outcome.final_url.to_string();
        let bytes =
            read_body_capped(outcome.response, &final_url_str, self.config.max_body_bytes).await?;

        let final_url = FeedUrl::parse(&final_url_str).unwrap_or_else(|_| url.clone());
        Ok(FeedFetchOutcome::Updated(FetchedFeed {
            permanent_redirect: outcome.permanent_redirect,
            final_url,
            content_type,
            bytes,
            etag: next_etag,
            last_modified: next_last_modified,
            cache_max_age,
            fetched_at: UnixMillis::now(),
        }))
    }

    /// Fetches an HTML page for feed discovery or Readability full-article extraction.
    ///
    /// # Errors
    /// Returns [`FetchPageError`] on transport, redirect, HTTP status, or body-size failures.
    pub async fn fetch_html(&self, url: &ArticleUrl) -> Result<FetchedPage, FetchPageError> {
        let outcome = self
            .send_following_redirects(
                url.as_url(),
                HTML_ACCEPT_HEADER,
                None,
                None,
                self.config.timeout,
            )
            .await?;

        let status = outcome.response.status();
        let final_url_str = outcome.final_url.to_string();
        if !status.is_success() {
            return Err(FetchPageError::HttpStatus {
                status,
                url: final_url_str,
            });
        }

        let content_type = header_string(outcome.response.headers(), reqwest::header::CONTENT_TYPE);
        let bytes =
            read_body_capped(outcome.response, &final_url_str, self.config.max_body_bytes).await?;
        let body = String::from_utf8_lossy(&bytes).into_owned();
        let final_url = ArticleUrl::parse(&final_url_str).unwrap_or_else(|_| url.clone());

        Ok(FetchedPage {
            final_url,
            content_type,
            body,
            bytes,
        })
    }

    async fn send_following_redirects(
        &self,
        initial_url: &Url,
        accept: &str,
        etag: Option<&str>,
        last_modified: Option<&str>,
        timeout: Duration,
    ) -> Result<RedirectResponse, FetchFeedError> {
        let mut current_url = initial_url.clone();
        let mut permanent_redirect: Option<FeedUrl> = None;
        let mut still_permanent = true;

        for _ in 0..=self.config.max_redirects {
            let mut req = self
                .client
                .get(current_url.clone())
                .timeout(timeout)
                .header(ACCEPT, accept);

            if let Some(tag) = etag {
                req = req.header(IF_NONE_MATCH, tag);
            }
            if let Some(lm) = last_modified {
                req = req.header(IF_MODIFIED_SINCE, lm);
            }

            let response = req.send().await.map_err(|source| FetchFeedError::Request {
                url: current_url.to_string(),
                source,
            })?;

            let status = response.status();
            if !is_redirect_status(status) {
                return Ok(RedirectResponse {
                    response,
                    final_url: current_url,
                    permanent_redirect,
                });
            }

            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| FetchFeedError::InvalidRedirect {
                    url: current_url.to_string(),
                    reason: "missing or non-UTF-8 Location header".to_owned(),
                })?;

            let next_feed_url = resolve_redirect_url(&current_url, location).map_err(|err| {
                FetchFeedError::InvalidRedirect {
                    url: current_url.to_string(),
                    reason: err.to_string(),
                }
            })?;

            let is_permanent = matches!(
                status,
                StatusCode::MOVED_PERMANENTLY | StatusCode::PERMANENT_REDIRECT
            );
            if is_permanent && still_permanent {
                permanent_redirect = Some(next_feed_url.clone());
            } else {
                still_permanent = false;
            }

            current_url = next_feed_url.as_url().clone();
        }

        Err(FetchFeedError::TooManyRedirects {
            url: initial_url.to_string(),
            max_redirects: self.config.max_redirects,
        })
    }
}

enum ReadBodyError {
    Request { url: String, source: reqwest::Error },
    TooLarge { url: String, max_bytes: usize },
}

async fn read_body_capped(
    mut response: Response,
    url: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, ReadBodyError> {
    if let Some(content_len) = response.content_length()
        && usize::try_from(content_len).is_ok_and(|len| len > max_bytes)
    {
        return Err(ReadBodyError::TooLarge {
            url: url.to_owned(),
            max_bytes,
        });
    }

    let initial_cap = response
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .map_or(0, |len| len.min(max_bytes).min(256 * 1024));
    let mut buf = Vec::with_capacity(initial_cap);

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|source| ReadBodyError::Request {
            url: url.to_owned(),
            source,
        })?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ReadBodyError::TooLarge {
                url: url.to_owned(),
                max_bytes,
            });
        }
        buf.extend_from_slice(&chunk);
    }

    Ok(buf)
}

const fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

fn resolve_redirect_url(base: &Url, location: &str) -> Result<FeedUrl, ParseUrlError> {
    let joined = base
        .join(location.trim())
        .map_err(|source| ParseUrlError::InvalidSyntax {
            input: location.to_owned(),
            source,
        })?;
    FeedUrl::parse(joined.as_str())
}

fn header_string(
    headers: &reqwest::header::HeaderMap,
    name: reqwest::header::HeaderName,
) -> Option<String> {
    headers
        .get(name)
        // Skip non-UTF-8 header values since HTTP caching/retry tokens are ASCII.
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn parse_cache_max_age(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = header_string(headers, CACHE_CONTROL)?;
    raw.split(',').find_map(|directive| {
        let trimmed = directive.trim();
        let (key, val) = trimmed.split_once('=')?;
        if !key.trim().eq_ignore_ascii_case("max-age") {
            return None;
        }
        // Ignore malformed max-age values instead of failing the feed fetch.
        let secs = val.trim().trim_matches('"').parse::<u64>().ok()?;
        Some(Duration::from_secs(secs))
    })
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap, now: SystemTime) -> Option<Duration> {
    let raw = header_string(headers, RETRY_AFTER)?;
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    // Ignore unparseable or past Retry-After dates and fall back to exponential backoff.
    let target = httpdate::parse_http_date(&raw).ok()?;
    target.duration_since(now).ok()
}

#[cfg(test)]
mod tests {
    use reqwest::header::HeaderValue;

    use super::*;

    #[test]
    fn parses_cache_control_max_age() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=3600"),
        );
        assert_eq!(
            parse_cache_max_age(&headers),
            Some(Duration::from_secs(3600))
        );

        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        assert_eq!(parse_cache_max_age(&headers), None);
    }

    #[test]
    fn parses_retry_after_delta_and_http_date() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("120"));
        assert_eq!(
            parse_retry_after(&headers, now),
            Some(Duration::from_secs(120))
        );

        let future = now + Duration::from_secs(90);
        let formatted = httpdate::fmt_http_date(future);
        let Ok(val) = HeaderValue::from_str(&formatted) else {
            panic!("formatted HTTP date should be a valid header value");
        };
        headers.insert(RETRY_AFTER, val);
        assert_eq!(
            parse_retry_after(&headers, now),
            Some(Duration::from_secs(90))
        );
    }
}
