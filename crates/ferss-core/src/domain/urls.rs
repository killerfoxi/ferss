//! Validated, normalized HTTP/HTTPS URL witness types.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

/// Error returned when parsing a feed or article URL fails validation.
#[derive(Debug, Error)]
pub enum ParseUrlError {
    /// Input string was empty or whitespace-only.
    #[error("URL cannot be empty")]
    Empty,
    /// Underlying `url` crate parse failure.
    #[error("invalid URL '{input}': {source}")]
    InvalidSyntax {
        /// Original raw input.
        input: String,
        /// Underlying URL parse error.
        #[source]
        source: url::ParseError,
    },
    /// Scheme was not `http` or `https`.
    #[error("unsupported URL scheme '{scheme}' in '{input}'; only http and https are allowed")]
    UnsupportedScheme {
        /// Scheme encountered.
        scheme: String,
        /// Original raw input.
        input: String,
    },
    /// URL did not include a host.
    #[error("URL '{input}' must include a host")]
    MissingHost {
        /// Original raw input.
        input: String,
    },
}

fn normalize_http_url(mut url: Url, input: &str) -> Result<Url, ParseUrlError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ParseUrlError::UnsupportedScheme {
            scheme: url.scheme().to_owned(),
            input: input.to_owned(),
        });
    }

    if url.host_str().is_none() {
        return Err(ParseUrlError::MissingHost {
            input: input.to_owned(),
        });
    }

    url.set_fragment(None);
    Ok(url)
}

fn parse_normalized_http_url(raw: &str, allow_implicit_https: bool) -> Result<Url, ParseUrlError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ParseUrlError::Empty);
    }

    let candidate = if allow_implicit_https && !trimmed.contains("://") {
        format!("https://{trimmed}")
    } else {
        trimmed.to_owned()
    };

    let url = Url::parse(&candidate).map_err(|source| ParseUrlError::InvalidSyntax {
        input: trimmed.to_owned(),
        source,
    })?;

    normalize_http_url(url, trimmed)
}

/// Canonical, normalized HTTP/HTTPS URL of an RSS, Atom, or JSON Feed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FeedUrl(Url);

impl FeedUrl {
    /// Parses a strict HTTP/HTTPS feed URL (scheme required).
    ///
    /// # Errors
    /// Returns [`ParseUrlError`] if the URL is empty, malformed, lacks a host,
    /// or uses a scheme other than `http` or `https`.
    pub fn parse(raw: &str) -> Result<Self, ParseUrlError> {
        parse_normalized_http_url(raw, false).map(Self)
    }

    /// Parses user-entered input, prepending `https://` when no scheme is provided.
    ///
    /// # Errors
    /// Returns [`ParseUrlError`] if the resulting URL is invalid or uses a
    /// non-HTTP/HTTPS scheme.
    pub fn parse_user_input(raw: &str) -> Result<Self, ParseUrlError> {
        parse_normalized_http_url(raw, true).map(Self)
    }

    /// Returns the normalized URL as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Returns the underlying parsed [`Url`].
    #[must_use]
    pub const fn as_url(&self) -> &Url {
        &self.0
    }
}

impl AsRef<str> for FeedUrl {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for FeedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<FeedUrl> for String {
    fn from(url: FeedUrl) -> Self {
        url.0.into()
    }
}

impl FromStr for FeedUrl {
    type Err = ParseUrlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for FeedUrl {
    type Error = ParseUrlError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

/// Validated HTTP/HTTPS URL of an article or feed website homepage.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ArticleUrl(Url);

impl ArticleUrl {
    /// Parses an absolute HTTP/HTTPS article or site URL.
    ///
    /// # Errors
    /// Returns [`ParseUrlError`] if the URL is empty, malformed, lacks a host,
    /// or uses a scheme other than `http` or `https`.
    pub fn parse(raw: &str) -> Result<Self, ParseUrlError> {
        parse_normalized_http_url(raw, false).map(Self)
    }

    /// Resolves a potentially relative link against a base URL.
    ///
    /// # Errors
    /// Returns [`ParseUrlError`] if resolution fails or produces a non-HTTP/HTTPS URL.
    pub fn resolve_against(base: &Url, href: &str) -> Result<Self, ParseUrlError> {
        let trimmed = href.trim();
        if trimmed.is_empty() {
            return Err(ParseUrlError::Empty);
        }
        let joined = base
            .join(trimmed)
            .map_err(|source| ParseUrlError::InvalidSyntax {
                input: trimmed.to_owned(),
                source,
            })?;
        normalize_http_url(joined, trimmed).map(Self)
    }

    /// Returns the normalized URL as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Returns the underlying parsed [`Url`].
    #[must_use]
    pub const fn as_url(&self) -> &Url {
        &self.0
    }
}

impl AsRef<str> for ArticleUrl {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for ArticleUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<ArticleUrl> for String {
    fn from(url: ArticleUrl) -> Self {
        url.0.into()
    }
}

impl FromStr for ArticleUrl {
    type Err = ParseUrlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for ArticleUrl {
    type Error = ParseUrlError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}
