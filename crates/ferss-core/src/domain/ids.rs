//! Strongly-typed identifiers and deterministic cross-device entry identity.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use super::time::UnixMillis;
use super::urls::{ArticleUrl, FeedUrl};

/// Error returned when parsing a UUID-backed identifier fails.
#[derive(Debug, Error)]
#[error("invalid identifier '{input}': {source}")]
pub struct ParseIdError {
    /// Raw string that failed to parse.
    pub input: String,
    /// Underlying UUID parse error.
    #[source]
    pub source: uuid::Error,
}

macro_rules! define_uuid_id {
    ($(#[$meta:meta])* $name:ident, $ctor_doc:literal, $ctor:expr) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            #[doc = $ctor_doc]
            #[must_use]
            pub fn new() -> Self {
                Self($ctor)
            }

            /// Returns the underlying UUID value.
            #[must_use]
            pub const fn as_uuid(self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl FromStr for $name {
            type Err = ParseIdError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Uuid::parse_str(s)
                    .map(Self)
                    .map_err(|source| ParseIdError {
                        input: s.to_owned(),
                        source,
                    })
            }
        }
    };
}

define_uuid_id!(
    /// Unique identifier for a subscribed feed.
    FeedId,
    "Generates a new time-ordered `UUIDv7` identifier.",
    Uuid::now_v7()
);

define_uuid_id!(
    /// Unique identifier for a feed folder.
    FolderId,
    "Generates a new time-ordered `UUIDv7` identifier.",
    Uuid::now_v7()
);

define_uuid_id!(
    /// Unique local identifier for a stored feed entry.
    EntryId,
    "Generates a new time-ordered `UUIDv7` identifier.",
    Uuid::now_v7()
);

define_uuid_id!(
    /// Unique identifier for an append-only sync event.
    EventId,
    "Generates a new time-ordered `UUIDv7` identifier.",
    Uuid::now_v7()
);

define_uuid_id!(
    /// Persistent random identifier for this local `ferss` device instance.
    DeviceId,
    "Generates a new random `UUIDv4` identifier.",
    Uuid::new_v4()
);

define_uuid_id!(
    /// Unique identifier for an entry triage rule.
    TriageRuleId,
    "Generates a new time-ordered `UUIDv7` identifier.",
    Uuid::now_v7()
);

define_uuid_id!(
    /// Unique identifier for an asynchronous feed subscription job.
    SubscribeJobId,
    "Generates a new time-ordered `UUIDv7` identifier.",
    Uuid::now_v7()
);

/// Error returned when parsing a stored [`EntryUid`] fails.
#[derive(Debug, Error)]
#[error("invalid entry UID '{input}': expected 64 lowercase hexadecimal characters")]
pub struct ParseEntryUidError {
    /// Raw value that failed validation.
    pub input: String,
}

/// Canonical identity source used to derive a deterministic cross-device [`EntryUid`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryIdentity<'a> {
    /// Feed-provided `<guid>` / Atom `<id>` / JSON Feed `id` (highest priority).
    Guid(&'a str),
    /// Canonical article link URL when no guid/id is present.
    Url(&'a ArticleUrl),
    /// Deterministic content fallback when neither guid nor URL exists.
    ContentFallback {
        /// Entry title.
        title: &'a str,
        /// Entry publication timestamp.
        published_at: UnixMillis,
        /// Leading snippet of plain text content.
        content_prefix: &'a str,
    },
}

impl<'a> EntryIdentity<'a> {
    /// Selects the highest-priority canonical identity (`Guid` > `Url` > `ContentFallback`).
    ///
    /// Empty or whitespace-only `guid` values are ignored so resolution falls
    /// through to `url` and then `ContentFallback`.
    #[must_use]
    pub fn from_parts(
        guid: Option<&'a str>,
        url: Option<&'a ArticleUrl>,
        title: &'a str,
        published_at: UnixMillis,
        content_prefix: &'a str,
    ) -> Self {
        guid.map(str::trim)
            .filter(|g| !g.is_empty())
            .map(Self::Guid)
            .or_else(|| url.map(Self::Url))
            .unwrap_or(Self::ContentFallback {
                title,
                published_at,
                content_prefix,
            })
    }
}

/// Deterministic cross-device SHA-256 hex identifier for an entry.
///
/// Computed from `(normalized_feed_url, canonical_item_key)` so independent
/// devices fetching the same feed converge on identical identifiers for sync.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EntryUid(String);

impl EntryUid {
    /// Derives a deterministic [`EntryUid`] from the canonical feed URL and item identity.
    #[must_use]
    pub fn derive(feed_url: &FeedUrl, identity: EntryIdentity<'_>) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(feed_url.as_str().as_bytes());
        hasher.update([0]);

        match identity {
            EntryIdentity::Guid(guid) => {
                hasher.update(b"guid:");
                hasher.update(guid.trim().as_bytes());
            }
            EntryIdentity::Url(url) => {
                hasher.update(b"url:");
                hasher.update(url.as_str().as_bytes());
            }
            EntryIdentity::ContentFallback {
                title,
                published_at,
                content_prefix,
            } => {
                let mut inner = Sha256::new();
                inner.update(title.trim().as_bytes());
                inner.update([0]);
                inner.update(published_at.as_millis().to_be_bytes());
                inner.update([0]);
                let prefix: String = content_prefix.chars().take(256).collect();
                inner.update(prefix.as_bytes());
                hasher.update(b"fallback:");
                hasher.update(inner.finalize());
            }
        }

        let digest = hasher.finalize();
        Self(encode_lower_hex(&digest))
    }

    /// Returns the 64-character lowercase hex representation.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for EntryUid {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EntryUid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<EntryUid> for String {
    fn from(uid: EntryUid) -> Self {
        uid.0
    }
}

impl FromStr for EntryUid {
    type Err = ParseEntryUidError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let is_valid = s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));

        is_valid
            .then(|| Self(s.to_owned()))
            .ok_or_else(|| ParseEntryUidError {
                input: s.to_owned(),
            })
    }
}

impl TryFrom<String> for EntryUid {
    type Error = ParseEntryUidError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

fn encode_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}
