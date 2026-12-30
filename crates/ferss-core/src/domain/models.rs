//! Core domain entities, query descriptors, and sync event representations.

use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::ids::{
    DeviceId, EntryId, EntryUid, EventId, FeedId, FolderId, SubscribeJobId, TriageRuleId,
};
use super::text::{FeedTitle, FolderName, SanitizedHtml};
use super::time::{HlcTimestamp, UnixMillis};
use super::triage::{ConfidenceScore, FilterState, RulePattern, TriageAction, TriageMatcher};
use super::urls::{ArticleUrl, FeedUrl};

/// A user-defined folder grouping feeds in the sidebar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    /// Unique folder identifier.
    pub id: FolderId,
    /// Display name.
    pub name: FolderName,
    /// Explicit ordering index.
    pub sort_order: i64,
    /// Creation timestamp.
    pub created_at: UnixMillis,
    /// Last modification timestamp.
    pub updated_at: UnixMillis,
}

/// A subscribed RSS, Atom, or JSON feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Feed {
    /// Unique feed identifier.
    pub id: FeedId,
    /// Canonical feed URL.
    pub feed_url: FeedUrl,
    /// Optional website homepage URL.
    pub site_url: Option<ArticleUrl>,
    /// Title discovered from the feed itself.
    pub title: FeedTitle,
    /// Optional user-configured display title override.
    pub custom_title: Option<FeedTitle>,
    /// Folder containing this feed, or `None` if uncategorized.
    pub folder_id: Option<FolderId>,
    /// Last HTTP `ETag` for conditional GET.
    pub etag: Option<String>,
    /// Last HTTP `Last-Modified` header for conditional GET.
    pub last_modified: Option<String>,
    /// Full-article Readability extraction mode for entries in this feed.
    pub full_text_mode: FullTextMode,
    /// Optional per-feed polling interval override in seconds.
    pub poll_interval_secs: Option<u64>,
    /// Scheduled timestamp of the next background poll.
    pub next_poll_at: UnixMillis,
    /// Timestamp of the last fetch attempt.
    pub last_fetched_at: Option<UnixMillis>,
    /// Timestamp of the last successful HTTP 200/304 poll.
    pub last_success_at: Option<UnixMillis>,
    /// Count of consecutive fetch failures driving exponential backoff.
    pub consecutive_failures: u32,
    /// Most recent fetch error message, if failing.
    pub last_error: Option<String>,
    /// Creation timestamp.
    pub created_at: UnixMillis,
    /// Last update timestamp.
    pub updated_at: UnixMillis,
}

impl Feed {
    /// Returns the user's custom title if set, otherwise the discovered feed title.
    #[must_use]
    pub fn display_title(&self) -> &str {
        self.custom_title
            .as_ref()
            .map_or_else(|| self.title.as_str(), FeedTitle::as_str)
    }
}

/// Input payload for subscribing to a new feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFeed {
    /// Canonical feed URL.
    pub feed_url: FeedUrl,
    /// Optional site homepage URL.
    pub site_url: Option<ArticleUrl>,
    /// Feed title.
    pub title: FeedTitle,
    /// Optional initial folder assignment.
    pub folder_id: Option<FolderId>,
    /// Full-article Readability extraction mode for entries in this feed.
    pub full_text_mode: FullTextMode,
}

/// Per-feed full-article Readability extraction mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FullTextMode {
    /// Extract full text only when requested manually (`f` or button click).
    #[default]
    Manual,
    /// Automatically extract full text when an entry is opened/expanded (and manually).
    OnExpand,
    /// Automatically extract new entries during background polling and lazily on expand.
    OnPoll,
}

/// Error returned when parsing a [`FullTextMode`] string fails.
#[derive(Debug, Error)]
#[error("invalid full_text_mode '{value}' (expected manual, on_expand, or on_poll)")]
pub struct ParseFullTextModeError {
    /// Unrecognized string value.
    pub value: String,
}

impl FullTextMode {
    /// Returns the canonical wire and UI string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::OnExpand => "on_expand",
            Self::OnPoll => "on_poll",
        }
    }

    /// Encodes the mode as the SQLite integer stored in `feeds.fetch_full_text`.
    ///
    /// Preserves legacy boolean values: `0` = `Manual`, `1` = `OnPoll`, `2` = `OnExpand`.
    #[must_use]
    pub const fn as_sql_int(self) -> i64 {
        match self {
            Self::Manual => 0,
            Self::OnPoll => 1,
            Self::OnExpand => 2,
        }
    }

    /// Decodes a SQLite integer from `feeds.fetch_full_text`.
    #[must_use]
    pub const fn from_sql_int(value: i64) -> Option<Self> {
        match value {
            0 => Some(Self::Manual),
            1 => Some(Self::OnPoll),
            2 => Some(Self::OnExpand),
            _ => None,
        }
    }

    /// Returns `true` when new entries should be extracted automatically during polling.
    #[must_use]
    pub const fn fetches_on_poll(self) -> bool {
        matches!(self, Self::OnPoll)
    }

    /// Returns `true` when unextracted entries should be fetched lazily on expand.
    #[must_use]
    pub const fn fetches_on_expand(self) -> bool {
        matches!(self, Self::OnExpand | Self::OnPoll)
    }
}

impl FromStr for FullTextMode {
    type Err = ParseFullTextModeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "manual" | "off" => Ok(Self::Manual),
            "on_expand" | "expand" => Ok(Self::OnExpand),
            "on_poll" | "poll" => Ok(Self::OnPoll),
            _ => Err(ParseFullTextModeError {
                value: s.to_owned(),
            }),
        }
    }
}

fn deserialize_full_text_mode_compat<'de, D>(deserializer: D) -> Result<FullTextMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct FullTextModeVisitor;

    impl serde::de::Visitor<'_> for FullTextModeVisitor {
        type Value = FullTextMode;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a full_text_mode string or legacy boolean")
        }

        fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
            Ok(if value {
                FullTextMode::OnPoll
            } else {
                FullTextMode::Manual
            })
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            value.parse::<FullTextMode>().map_err(E::custom)
        }
    }

    deserializer.deserialize_any(FullTextModeVisitor)
}

/// Editable user settings for an existing feed subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedUpdate {
    /// Optional custom display title override (`None` clears the override).
    pub custom_title: Option<FeedTitle>,
    /// Optional folder assignment (`None` moves the feed to Uncategorized).
    pub folder_id: Option<FolderId>,
    /// Full-article Readability extraction mode for entries in this feed.
    pub full_text_mode: FullTextMode,
}

/// HTTP caching metadata captured on a successful feed poll (200 or 304).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollSuccess {
    /// Updated `ETag` header, if sent by the server.
    pub etag: Option<String>,
    /// Updated `Last-Modified` header, if sent by the server.
    pub last_modified: Option<String>,
    /// Timestamp when the poll completed.
    pub fetched_at: UnixMillis,
    /// Scheduled timestamp for the next poll.
    pub next_poll_at: UnixMillis,
}

/// Input payload for inserting a freshly parsed feed entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEntry {
    /// Deterministic cross-device entry identifier.
    pub entry_uid: EntryUid,
    /// Parent feed identifier.
    pub feed_id: FeedId,
    /// Raw guid/id string from the feed, if present.
    pub guid: Option<String>,
    /// Canonical article link, if present.
    pub url: Option<ArticleUrl>,
    /// Entry title (may be empty if the feed omitted one).
    pub title: String,
    /// Author name, if present.
    pub author: Option<String>,
    /// Sanitized summary HTML.
    pub summary_html: Option<SanitizedHtml>,
    /// Sanitized main body HTML from the feed.
    pub content_html: Option<SanitizedHtml>,
    /// Sanitized Readability full-text HTML, if already extracted.
    pub full_text_html: Option<SanitizedHtml>,
    /// Stripped plain text for full-text search and list snippets.
    pub plain_text: String,
    /// Publication timestamp (or fallback fetch timestamp).
    pub published_at: UnixMillis,
    /// Ingestion timestamp.
    pub fetched_at: UnixMillis,
}

/// Read state of a stored entry, guaranteeing `read_at` is present if and only if read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReadState {
    /// Entry has not been read yet.
    Unread,
    /// Entry was marked read at the recorded timestamp.
    Read {
        /// Timestamp when the entry was marked read.
        read_at: UnixMillis,
    },
}

impl ReadState {
    /// Returns `true` when the entry has been marked read.
    #[must_use]
    pub const fn is_read(self) -> bool {
        matches!(self, Self::Read { .. })
    }

    /// Returns the timestamp when the entry was marked read, if read.
    #[must_use]
    pub const fn read_at(self) -> Option<UnixMillis> {
        match self {
            Self::Unread => None,
            Self::Read { read_at } => Some(read_at),
        }
    }
}

/// A stored entry hydrated with feed metadata and session "new" indicator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamEntry {
    /// Local entry ID.
    pub id: EntryId,
    /// Cross-device canonical entry UID.
    pub entry_uid: EntryUid,
    /// Parent feed ID.
    pub feed_id: FeedId,
    /// Effective display title of the parent feed.
    pub feed_title: FeedTitle,
    /// Raw feed guid/id.
    pub guid: Option<String>,
    /// Canonical article URL.
    pub url: Option<ArticleUrl>,
    /// Entry title.
    pub title: String,
    /// Optional author.
    pub author: Option<String>,
    /// Sanitized summary HTML.
    pub summary_html: Option<SanitizedHtml>,
    /// Sanitized feed content HTML.
    pub content_html: Option<SanitizedHtml>,
    /// Sanitized on-demand Readability full-text HTML.
    pub full_text_html: Option<SanitizedHtml>,
    /// Plain-text body for snippets & search.
    pub plain_text: String,
    /// Published timestamp.
    pub published_at: UnixMillis,
    /// First-seen ingestion timestamp.
    pub fetched_at: UnixMillis,
    /// Read/unread state and read timestamp.
    pub read_state: ReadState,
    /// `true` when `!read_state.is_read() && fetched_at > last_visit_at`.
    pub is_new: bool,
    /// Triage filter state (`Normal`, `Muted`, or `Highlighted`).
    pub filter_state: FilterState,
    /// Optional confidence score produced by semantic triage.
    pub relevance_score: Option<ConfidenceScore>,
    /// Optional human-readable explanation of why triage classified this entry.
    pub filter_reason: Option<String>,
    /// Parent feed's full-text Readability extraction mode.
    pub full_text_mode: FullTextMode,
    /// Last modification timestamp.
    pub updated_at: UnixMillis,
}

impl StreamEntry {
    /// Selects the richest available sanitized HTML body (`full_text` > `content` > `summary`).
    #[must_use]
    pub fn preferred_body_html(&self) -> Option<&SanitizedHtml> {
        self.full_text_html
            .as_ref()
            .or(self.content_html.as_ref())
            .or(self.summary_html.as_ref())
    }
}

/// Feed paired with live unread/new entry counts for the sidebar and Home Overview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedOverview {
    /// Subscribed feed metadata.
    pub feed: Feed,
    /// Count of unread entries in this feed.
    pub unread_count: u64,
    /// Count of unread entries fetched since `last_visit_at`.
    pub new_count: u64,
    /// Total stored entries in this feed.
    pub total_count: u64,
}

/// Folder paired with aggregated counts and its member feeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderOverview {
    /// Folder metadata.
    pub folder: Folder,
    /// Sum of unread counts across feeds in this folder.
    pub unread_count: u64,
    /// Sum of new counts across feeds in this folder.
    pub new_count: u64,
    /// Member feeds in display order.
    pub feeds: Vec<FeedOverview>,
}

/// Complete navigation & overview snapshot for the sidebar and Home Overview page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarSummary {
    /// Total unread entries across all feeds.
    pub total_unread: u64,
    /// Total new entries since `last_visit_at` across all feeds.
    pub total_new: u64,
    /// Total muted entries currently surfaced in the Filtered audit stream.
    pub total_filtered: u64,
    /// Folders with their nested feeds.
    pub folders: Vec<FolderOverview>,
    /// Feeds not assigned to any folder.
    pub uncategorized: Vec<FeedOverview>,
}

/// Scope of an entry stream or bulk mark-read operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamScope {
    /// All subscribed feeds.
    All,
    /// All feeds belonging to a specific folder.
    Folder(FolderId),
    /// A single subscribed feed.
    Feed(FeedId),
    /// Entries muted by triage rules (audit view).
    Filtered,
}

/// Filter for entry read state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadFilter {
    /// Show only unread entries.
    #[default]
    #[serde(rename = "unread")]
    UnreadOnly,
    /// Show both read and unread entries.
    All,
}

/// Error returned when parsing a [`ReadFilter`] string fails.
#[derive(Debug, Error)]
#[error("unknown read filter '{value}'")]
pub struct ParseReadFilterError {
    /// Unrecognized string value.
    pub value: String,
}

impl ReadFilter {
    /// Returns the canonical serialized value (`"unread"` or `"all"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnreadOnly => "unread",
            Self::All => "all",
        }
    }
}

impl FromStr for ReadFilter {
    type Err = ParseReadFilterError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("unread") {
            Ok(Self::UnreadOnly)
        } else if trimmed.eq_ignore_ascii_case("all") {
            Ok(Self::All)
        } else {
            Err(ParseReadFilterError {
                value: s.to_owned(),
            })
        }
    }
}

/// Ordering for stream entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SortOrder {
    /// Most recently published entries first.
    #[default]
    #[serde(rename = "newest")]
    NewestFirst,
    /// Oldest entries first (useful for serialized blogs/comics).
    #[serde(rename = "oldest")]
    OldestFirst,
}

/// Error returned when parsing a [`SortOrder`] string fails.
#[derive(Debug, Error)]
#[error("unknown sort order '{value}'")]
pub struct ParseSortOrderError {
    /// Unrecognized string value.
    pub value: String,
}

impl SortOrder {
    /// Returns the canonical serialized value (`"newest"` or `"oldest"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NewestFirst => "newest",
            Self::OldestFirst => "oldest",
        }
    }
}

impl FromStr for SortOrder {
    type Err = ParseSortOrderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("newest") {
            Ok(Self::NewestFirst)
        } else if trimmed.eq_ignore_ascii_case("oldest") {
            Ok(Self::OldestFirst)
        } else {
            Err(ParseSortOrderError {
                value: s.to_owned(),
            })
        }
    }
}

/// Display density mode for a stream view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamViewMode {
    /// Full sanitized entry cards stacked vertically.
    #[default]
    Expanded,
    /// Dense single-line headlines that expand inline.
    List,
}

/// Error returned when parsing a [`StreamViewMode`] string fails.
#[derive(Debug, Error)]
#[error("unknown stream view mode '{value}'")]
pub struct ParseStreamViewModeError {
    /// Unrecognized string value.
    pub value: String,
}

impl StreamViewMode {
    /// Returns the canonical serialized value (`"expanded"` or `"list"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Expanded => "expanded",
            Self::List => "list",
        }
    }
}

impl FromStr for StreamViewMode {
    type Err = ParseStreamViewModeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("expanded") {
            Ok(Self::Expanded)
        } else if trimmed.eq_ignore_ascii_case("list") {
            Ok(Self::List)
        } else {
            Err(ParseStreamViewModeError {
                value: s.to_owned(),
            })
        }
    }
}

/// Preferred typeface family for reading article prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadingFont {
    /// Bundled IBM Plex Sans (default).
    #[default]
    Sans,
    /// Bundled Literata editorial serif for long-form reading.
    Serif,
    /// Native OS system UI sans-serif.
    System,
}

/// Error returned when parsing a [`ReadingFont`] string fails.
#[derive(Debug, Error)]
#[error("unknown reading font '{value}'")]
pub struct ParseReadingFontError {
    /// Unrecognized string value.
    pub value: String,
}

impl ReadingFont {
    /// Returns the canonical serialized value (`"sans"`, `"serif"`, or `"system"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sans => "sans",
            Self::Serif => "serif",
            Self::System => "system",
        }
    }
}

impl FromStr for ReadingFont {
    type Err = ParseReadingFontError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("sans") {
            Ok(Self::Sans)
        } else if trimmed.eq_ignore_ascii_case("serif") {
            Ok(Self::Serif)
        } else if trimmed.eq_ignore_ascii_case("system") {
            Ok(Self::System)
        } else {
            Err(ParseReadingFontError {
                value: s.to_owned(),
            })
        }
    }
}

/// Persisted user interface reading defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UiPreferences {
    /// Default stream view density (`Expanded` or `List`).
    pub default_view: StreamViewMode,
    /// Default stream read filter (`UnreadOnly` or `All`).
    pub default_filter: ReadFilter,
    /// Default stream sort order (`NewestFirst` or `OldestFirst`).
    pub default_sort: SortOrder,
    /// Preferred reading typeface family (`Sans`, `Serif`, or `System`).
    #[serde(default)]
    pub reading_font: ReadingFont,
}

/// Parameters for querying a paginated entry stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamQuery {
    /// Which feeds to include.
    pub scope: StreamScope,
    /// Unread-only vs all entries.
    pub read_filter: ReadFilter,
    /// Newest-first vs oldest-first.
    pub sort: SortOrder,
    /// Maximum entries to return in one page.
    pub limit: u32,
    /// Row offset for pagination.
    pub offset: u32,
}

/// A full-text search result with Tantivy BM25 score and highlighted snippet.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    /// Matched entry.
    pub entry: StreamEntry,
    /// Relevance score returned by Tantivy FTS.
    pub score: f64,
    /// Highlighted snippet for display.
    pub snippet_html: String,
}

/// Session-gap watermark tracking what counts as "New since last visit".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWatermark {
    /// Entries fetched strictly after this timestamp (and still unread) show as "New".
    pub last_visit_at: UnixMillis,
    /// Most recent user interaction timestamp.
    pub last_activity_at: UnixMillis,
}

/// Retention policy governing background pruning of read entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionPolicy {
    /// Maximum age in days for read entries before pruning.
    pub max_read_age_days: u32,
    /// Maximum number of read entries retained per feed.
    pub max_read_per_feed: u32,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            max_read_age_days: 90,
            max_read_per_feed: 500,
        }
    }
}

/// Summary statistics returned by a retention pruning pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PruneStats {
    /// Number of read entries pruned by age or per-feed cap.
    pub entries_pruned: u64,
}

/// Aggregate record counts for a single user store (used by admin dashboards).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StoreStats {
    /// Active subscribed feed count.
    pub feed_count: u64,
    /// Active folder count.
    pub folder_count: u64,
    /// Total stored entry count (read and unread).
    pub entry_count: u64,
    /// Unread entry count.
    pub unread_count: u64,
}

/// Summary statistics returned after permanently purging a feed and its content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PurgeFeedStats {
    /// Number of stored entries permanently removed with the feed.
    pub entries_removed: u64,
}

/// Summary statistics returned after clearing all entries from a store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ClearEntriesStats {
    /// Number of stored entries permanently removed.
    pub entries_removed: u64,
}

/// High-level entity domain recorded in `sync_events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncEntityType {
    /// Feed subscription lifecycle & settings.
    Feed,
    /// Folder lifecycle & naming.
    Folder,
    /// Entry read/unread state transitions.
    EntryState,
    /// Entry triage rule definitions.
    TriageRule,
}

/// Error returned when parsing a [`SyncEntityType`] string fails.
#[derive(Debug, Error)]
#[error("unknown sync entity_type '{value}'")]
pub struct ParseSyncEntityTypeError {
    /// Unrecognized string value.
    pub value: String,
}

impl SyncEntityType {
    /// Returns the canonical database string value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Feed => "feed",
            Self::Folder => "folder",
            Self::EntryState => "entry_state",
            Self::TriageRule => "triage_rule",
        }
    }
}

impl FromStr for SyncEntityType {
    type Err = ParseSyncEntityTypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "feed" => Ok(Self::Feed),
            "folder" => Ok(Self::Folder),
            "entry_state" => Ok(Self::EntryState),
            "triage_rule" => Ok(Self::TriageRule),
            _ => Err(ParseSyncEntityTypeError {
                value: s.to_owned(),
            }),
        }
    }
}

/// Structured user mutation recorded in the append-only `sync_events` log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SyncOp {
    /// User subscribed to a feed.
    Subscribe {
        /// Canonical feed URL.
        feed_url: FeedUrl,
        /// Initial title.
        title: FeedTitle,
        /// Optional assigned folder.
        folder_id: Option<FolderId>,
    },
    /// User unsubscribed from a feed (tombstone).
    Unsubscribe {
        /// Canonical feed URL.
        feed_url: FeedUrl,
    },
    /// User updated feed display title, folder, or auto full-text setting.
    UpdateFeed {
        /// Canonical feed URL.
        feed_url: FeedUrl,
        /// Custom title override, if any.
        custom_title: Option<FeedTitle>,
        /// Assigned folder, if any.
        folder_id: Option<FolderId>,
        /// Full-text Readability extraction mode.
        #[serde(
            alias = "fetch_full_text",
            deserialize_with = "deserialize_full_text_mode_compat"
        )]
        full_text_mode: FullTextMode,
    },
    /// User created a folder.
    CreateFolder {
        /// Folder name.
        name: FolderName,
    },
    /// User renamed a folder.
    RenameFolder {
        /// New folder name.
        name: FolderName,
    },
    /// User deleted a folder (tombstone).
    DeleteFolder,
    /// User reordered folders in the sidebar.
    ReorderFolders {
        /// Ordered list of active folder IDs.
        folder_ids: Vec<FolderId>,
    },
    /// User marked a single entry read.
    MarkRead {
        /// Deterministic cross-device entry UID.
        entry_uid: EntryUid,
        /// Timestamp when marked read.
        read_at: UnixMillis,
    },
    /// User marked a single entry unread ("Keep Unread").
    MarkUnread {
        /// Deterministic cross-device entry UID.
        entry_uid: EntryUid,
    },
    /// User marked all entries in a scope read up to a snapshot timestamp.
    MarkAllReadBefore {
        /// Scope string (`all`, `folder:<id>`, or `feed:<url>`).
        scope: String,
        /// Upper bound on `fetched_at`.
        fetched_at_lte: UnixMillis,
        /// Timestamp when marked read.
        read_at: UnixMillis,
    },
    /// User created or updated a triage rule.
    UpsertTriageRule {
        /// Rule identifier.
        rule_id: TriageRuleId,
        /// Optional feed scope (`None` for global rules).
        feed_id: Option<FeedId>,
        /// Human-readable rule name.
        name: RulePattern,
        /// Rule action (`Mute` or `Highlight`).
        action: TriageAction,
        /// Matcher predicate.
        matcher: TriageMatcher,
        /// Whether the rule is enabled.
        enabled: bool,
    },
    /// User deleted a triage rule (tombstone).
    DeleteTriageRule,
    /// Triage state updated for an entry (by rule evaluation or manual unmute).
    UpdateEntryTriage {
        /// Deterministic cross-device entry UID.
        entry_uid: EntryUid,
        /// Resulting filter state.
        filter_state: FilterState,
        /// Optional semantic confidence score.
        relevance_score: Option<ConfidenceScore>,
        /// Optional human-readable reason.
        filter_reason: Option<String>,
    },
}

impl SyncOp {
    /// Returns the short operation name stored in `sync_events.op`.
    #[must_use]
    pub const fn op_name(&self) -> &'static str {
        match self {
            Self::Subscribe { .. } => "subscribe",
            Self::Unsubscribe { .. } => "unsubscribe",
            Self::UpdateFeed { .. } => "update_feed",
            Self::CreateFolder { .. } => "create_folder",
            Self::RenameFolder { .. } => "rename_folder",
            Self::DeleteFolder => "delete_folder",
            Self::ReorderFolders { .. } => "reorder_folders",
            Self::MarkRead { .. } => "mark_read",
            Self::MarkUnread { .. } => "mark_unread",
            Self::MarkAllReadBefore { .. } => "mark_all_read_before",
            Self::UpsertTriageRule { .. } => "upsert_triage_rule",
            Self::DeleteTriageRule => "delete_triage_rule",
            Self::UpdateEntryTriage { .. } => "update_entry_triage",
        }
    }
}

/// An append-only local-first synchronization event persisted in `sync_events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncEvent {
    /// Unique event identifier.
    pub event_id: EventId,
    /// Originating device identifier.
    pub device_id: DeviceId,
    /// Hybrid Logical Clock timestamp for deterministic LWW ordering.
    pub hlc_ts: HlcTimestamp,
    /// Target entity category.
    pub entity_type: SyncEntityType,
    /// Cross-device entity key (`feed_url`, `folder_id`, or `entry_uid`).
    pub entity_id: String,
    /// Operation payload.
    pub op: SyncOp,
    /// Timestamp when acknowledged by a sync peer (`None` while unsynced).
    pub synced_at: Option<UnixMillis>,
}

/// Pipeline stage emitted during feed subscription and initial ingestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscribeStage {
    /// Persisting the new feed subscription row.
    Saving,
    /// Downloading the feed document from the remote server.
    Fetching,
    /// Parsing the RSS, Atom, or JSON Feed payload.
    Parsing,
    /// Evaluating enabled triage filter rules on unseen entries.
    Classifying,
    /// Inserting triaged entries and updating the search index.
    SavingEntries,
    /// Extracting full article HTML via Readability for new entries.
    ExtractingFullText,
    /// Subscription and initial refresh finished.
    Completed,
    /// Subscription failed before completion.
    Failed,
}

/// Live progress snapshot reported while subscribing to a feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeProgress {
    /// Active pipeline stage.
    pub stage: SubscribeStage,
    /// Overall completion percentage (`0..=100`).
    pub percent: u8,
    /// Completed item count for multi-item stages (`Classifying`, `ExtractingFullText`).
    pub current: Option<usize>,
    /// Total item count for multi-item stages (`Classifying`, `ExtractingFullText`).
    pub total: Option<usize>,
    /// Human-readable status detail.
    pub detail: String,
}

/// Error category returned when an asynchronous subscribe job fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscribeFailureKind {
    /// The feed URL is already subscribed.
    Conflict,
    /// The requested folder does not exist.
    NotFound,
    /// Unexpected storage or internal error.
    Internal,
}

/// Status snapshot of an asynchronous feed subscription job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SubscribeJobStatus {
    /// Subscription and initial refresh are currently executing.
    Running {
        /// Latest pipeline progress update.
        progress: SubscribeProgress,
    },
    /// Subscription finished (initial fetch may record a recoverable `fetch_error`).
    Completed {
        /// Persisted feed subscription metadata.
        feed: Box<Feed>,
        /// Number of new entries inserted during the initial fetch.
        entries_added: usize,
        /// Number of newly inserted entries that had full text auto-extracted.
        full_text_extracted: usize,
        /// Recoverable initial fetch or parse error message, if any.
        fetch_error: Option<String>,
        /// Terminal progress snapshot (`100%`).
        progress: SubscribeProgress,
    },
    /// Subscription failed before completing.
    Failed {
        /// Human-readable error message.
        error: String,
        /// Failure category for HTTP status mapping.
        kind: SubscribeFailureKind,
        /// Progress snapshot at the point of failure.
        progress: SubscribeProgress,
    },
}

/// Snapshot binding a [`SubscribeJobId`] to its current [`SubscribeJobStatus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeJobSnapshot {
    /// Identifier of the background subscribe job.
    pub job_id: SubscribeJobId,
    /// Current status and progress payload.
    pub status: SubscribeJobStatus,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_text_mode_parses_aliases_and_sql_ints() {
        assert_eq!(
            "manual".parse::<FullTextMode>().ok(),
            Some(FullTextMode::Manual)
        );
        assert_eq!(
            "off".parse::<FullTextMode>().ok(),
            Some(FullTextMode::Manual)
        );
        assert_eq!(
            "on_expand".parse::<FullTextMode>().ok(),
            Some(FullTextMode::OnExpand)
        );
        assert_eq!(
            "expand".parse::<FullTextMode>().ok(),
            Some(FullTextMode::OnExpand)
        );
        assert_eq!(
            "on_poll".parse::<FullTextMode>().ok(),
            Some(FullTextMode::OnPoll)
        );
        assert_eq!(
            "poll".parse::<FullTextMode>().ok(),
            Some(FullTextMode::OnPoll)
        );
        assert!("bogus".parse::<FullTextMode>().is_err());

        for mode in [
            FullTextMode::Manual,
            FullTextMode::OnExpand,
            FullTextMode::OnPoll,
        ] {
            assert_eq!(FullTextMode::from_sql_int(mode.as_sql_int()), Some(mode));
        }
        assert_eq!(FullTextMode::Manual.as_sql_int(), 0);
        assert_eq!(FullTextMode::OnPoll.as_sql_int(), 1);
        assert_eq!(FullTextMode::OnExpand.as_sql_int(), 2);
        assert_eq!(FullTextMode::from_sql_int(99), None);

        assert!(!FullTextMode::Manual.fetches_on_poll());
        assert!(!FullTextMode::Manual.fetches_on_expand());
        assert!(!FullTextMode::OnExpand.fetches_on_poll());
        assert!(FullTextMode::OnExpand.fetches_on_expand());
        assert!(FullTextMode::OnPoll.fetches_on_poll());
        assert!(FullTextMode::OnPoll.fetches_on_expand());
    }

    #[test]
    fn sync_op_update_feed_deserializes_legacy_bool_and_mode_string()
    -> Result<(), serde_json::Error> {
        let legacy_true: SyncOp = serde_json::from_str(
            r#"{"op":"update_feed","feed_url":"https://example.com/feed.xml","custom_title":null,"folder_id":null,"fetch_full_text":true}"#,
        )?;
        assert!(matches!(
            legacy_true,
            SyncOp::UpdateFeed {
                full_text_mode: FullTextMode::OnPoll,
                ..
            }
        ));

        let legacy_false: SyncOp = serde_json::from_str(
            r#"{"op":"update_feed","feed_url":"https://example.com/feed.xml","custom_title":null,"folder_id":null,"fetch_full_text":false}"#,
        )?;
        assert!(matches!(
            legacy_false,
            SyncOp::UpdateFeed {
                full_text_mode: FullTextMode::Manual,
                ..
            }
        ));

        let modern_expand: SyncOp = serde_json::from_str(
            r#"{"op":"update_feed","feed_url":"https://example.com/feed.xml","custom_title":null,"folder_id":null,"full_text_mode":"on_expand"}"#,
        )?;
        assert!(matches!(
            modern_expand,
            SyncOp::UpdateFeed {
                full_text_mode: FullTextMode::OnExpand,
                ..
            }
        ));

        let encoded = serde_json::to_string(&modern_expand)?;
        assert!(encoded.contains(r#""full_text_mode":"on_expand""#));
        Ok(())
    }
}
