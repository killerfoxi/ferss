//! Validated domain text and sanitized HTML witness types.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::urls::FeedUrl;

/// Maximum allowed character count for a folder name.
pub const MAX_FOLDER_NAME_CHARS: usize = 120;

/// Error returned when parsing a [`FolderName`].
#[derive(Debug, Error)]
pub enum ParseFolderNameError {
    /// Folder name was empty or whitespace-only.
    #[error("folder name cannot be empty")]
    Empty,
    /// Folder name exceeded [`MAX_FOLDER_NAME_CHARS`].
    #[error("folder name is too long ({len} chars; max {MAX_FOLDER_NAME_CHARS})")]
    TooLong {
        /// Actual character length.
        len: usize,
    },
    /// Folder name contained ASCII/Unicode control characters.
    #[error("folder name cannot contain control characters")]
    ControlChars,
}

/// Validated, non-empty folder name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FolderName(String);

impl FolderName {
    /// Parses and validates a folder name.
    ///
    /// # Errors
    /// Returns [`ParseFolderNameError`] if the trimmed name is empty, too long,
    /// or contains control characters.
    pub fn parse(raw: &str) -> Result<Self, ParseFolderNameError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ParseFolderNameError::Empty);
        }
        let len = trimmed.chars().count();
        if len > MAX_FOLDER_NAME_CHARS {
            return Err(ParseFolderNameError::TooLong { len });
        }
        if trimmed.chars().any(char::is_control) {
            return Err(ParseFolderNameError::ControlChars);
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Returns the folder name as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for FolderName {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for FolderName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<FolderName> for String {
    fn from(name: FolderName) -> Self {
        name.0
    }
}

impl FromStr for FolderName {
    type Err = ParseFolderNameError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for FolderName {
    type Error = ParseFolderNameError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

/// Error returned when parsing a [`FeedTitle`].
#[derive(Debug, Error)]
#[error("feed title cannot be empty")]
pub struct ParseFeedTitleError;

/// Validated, non-empty feed title.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FeedTitle(String);

impl FeedTitle {
    /// Parses a non-empty feed title.
    ///
    /// # Errors
    /// Returns [`ParseFeedTitleError`] if the trimmed title is empty.
    pub fn parse(raw: &str) -> Result<Self, ParseFeedTitleError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ParseFeedTitleError);
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Builds a guaranteed non-empty [`FeedTitle`], falling back to the feed URL's host or full URL.
    #[must_use]
    pub fn from_optional_or_url(raw: Option<&str>, fallback: &FeedUrl) -> Self {
        // Blank or absent feed titles intentionally fall back to the URL host/string.
        raw.and_then(|s| Self::parse(s).ok()).unwrap_or_else(|| {
            let label = fallback
                .as_url()
                .host_str()
                .unwrap_or_else(|| fallback.as_str());
            Self(label.to_owned())
        })
    }

    /// Returns the feed title as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for FeedTitle {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for FeedTitle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<FeedTitle> for String {
    fn from(title: FeedTitle) -> Self {
        title.0
    }
}

impl FromStr for FeedTitle {
    type Err = ParseFeedTitleError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for FeedTitle {
    type Error = ParseFeedTitleError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

/// Witness type representing HTML that has passed strict allowlist sanitization.
///
/// The inner string is private so raw untrusted feed HTML cannot accidentally
/// be stored or rendered without going through sanitization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SanitizedHtml(String);

impl SanitizedHtml {
    /// Wraps HTML that has already been sanitized by the sanitizer or read back
    /// from trusted database columns that only ever store sanitized HTML.
    #[must_use]
    pub const fn from_sanitized(html: String) -> Self {
        Self(html)
    }

    /// Returns the sanitized HTML slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns `true` if the sanitized HTML has no non-whitespace content.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl AsRef<str> for SanitizedHtml {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

/// Error returned when a full-text search query is empty.
#[derive(Debug, Error)]
#[error("search query cannot be empty")]
pub struct EmptySearchQueryError;

/// Validated, non-empty full-text search query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery(String);

impl SearchQuery {
    /// Parses a non-empty search query string.
    ///
    /// # Errors
    /// Returns [`EmptySearchQueryError`] if the trimmed query is empty.
    pub fn parse(raw: &str) -> Result<Self, EmptySearchQueryError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(EmptySearchQueryError);
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Returns the normalized query string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for SearchQuery {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl FromStr for SearchQuery {
    type Err = EmptySearchQueryError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}
