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

/// Maximum allowed length in ASCII characters for a [`Username`].
pub const MAX_USERNAME_LEN: usize = 64;

/// Error returned when parsing a [`Username`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseUsernameError {
    /// Username was empty or whitespace-only.
    #[error("username cannot be empty")]
    Empty,
    /// Username exceeded [`MAX_USERNAME_LEN`].
    #[error("username is too long ({len} chars; max {MAX_USERNAME_LEN})")]
    TooLong {
        /// Actual normalized length.
        len: usize,
    },
    /// Username did not start with an ASCII alphanumeric character.
    #[error("username must start with an ASCII letter or digit")]
    InvalidStart,
    /// Username contained a disallowed character.
    #[error("username contains invalid character '{ch}'")]
    InvalidChar {
        /// Disallowed character encountered.
        ch: char,
    },
}

/// Validated, lowercase ASCII username safe to use as a single filesystem directory name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Username(String);

impl Username {
    /// Parses, trims, ASCII-lowercases, and validates a username.
    ///
    /// Valid usernames are 1..=[`MAX_USERNAME_LEN`] ASCII characters, start with `a..=z` or
    /// `0..=9`, and contain only `a..=z`, `0..=9`, `_`, or `-`.
    ///
    /// # Errors
    /// Returns [`ParseUsernameError`] if the normalized username is empty, does not start with an
    /// ASCII alphanumeric character, contains any disallowed character, or exceeds
    /// [`MAX_USERNAME_LEN`].
    pub fn parse(raw: &str) -> Result<Self, ParseUsernameError> {
        let normalized = raw.trim().to_ascii_lowercase();
        let mut chars = normalized.chars();
        let first = chars.next().ok_or(ParseUsernameError::Empty)?;
        if !first.is_ascii_alphanumeric() {
            return Err(ParseUsernameError::InvalidStart);
        }
        if let Some(ch) = chars.find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))) {
            return Err(ParseUsernameError::InvalidChar { ch });
        }
        // All characters are verified ASCII above, so byte length equals character count.
        let len = normalized.len();
        if len > MAX_USERNAME_LEN {
            return Err(ParseUsernameError::TooLong { len });
        }
        Ok(Self(normalized))
    }

    /// Returns the normalized username as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Username {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for Username {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<Username> for String {
    fn from(username: Username) -> Self {
        username.0
    }
}

impl FromStr for Username {
    type Err = ParseUsernameError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for Username {
    type Error = ParseUsernameError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_accepts_valid_and_normalizes() -> Result<(), ParseUsernameError> {
        let alice = Username::parse(" Alice_01 ")?;
        assert_eq!(alice.as_str(), "alice_01");
        assert_eq!(alice.to_string(), "alice_01");

        let mixed = Username::parse("a-b_9")?;
        assert_eq!(mixed.as_str(), "a-b_9");

        let max_len = "a".repeat(MAX_USERNAME_LEN);
        assert_eq!(Username::parse(&max_len)?.as_str(), max_len);
        Ok(())
    }

    #[test]
    fn username_rejects_invalid_inputs() {
        assert_eq!(Username::parse(""), Err(ParseUsernameError::Empty));
        assert_eq!(Username::parse("   "), Err(ParseUsernameError::Empty));
        assert_eq!(Username::parse(".."), Err(ParseUsernameError::InvalidStart));
        assert_eq!(
            Username::parse("../etc"),
            Err(ParseUsernameError::InvalidStart)
        );
        assert_eq!(
            Username::parse("-bad"),
            Err(ParseUsernameError::InvalidStart)
        );
        assert_eq!(
            Username::parse(".hidden"),
            Err(ParseUsernameError::InvalidStart)
        );
        assert_eq!(
            Username::parse("a/b"),
            Err(ParseUsernameError::InvalidChar { ch: '/' })
        );
        assert_eq!(
            Username::parse("a b"),
            Err(ParseUsernameError::InvalidChar { ch: ' ' })
        );
        assert_eq!(
            Username::parse(&"a".repeat(MAX_USERNAME_LEN + 1)),
            Err(ParseUsernameError::TooLong {
                len: MAX_USERNAME_LEN + 1,
            })
        );
        assert_eq!(
            Username::parse("éalice"),
            Err(ParseUsernameError::InvalidStart)
        );
        assert_eq!(
            Username::parse("alicé"),
            Err(ParseUsernameError::InvalidChar { ch: 'é' })
        );
        // Multi-byte UTF-8 exceeding MAX_USERNAME_LEN bytes reports invalid characters, not TooLong.
        assert_eq!(
            Username::parse(&"é".repeat(MAX_USERNAME_LEN)),
            Err(ParseUsernameError::InvalidStart)
        );
        assert_eq!(
            Username::parse(&format!("a{}", "é".repeat(MAX_USERNAME_LEN))),
            Err(ParseUsernameError::InvalidChar { ch: 'é' })
        );
    }
}
