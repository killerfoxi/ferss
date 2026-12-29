//! Core domain types, storage, feed processing, and synchronization primitives for `ferss`.

pub mod content;
pub mod db;
pub mod discovery;
pub mod domain;
pub mod fetch;
pub mod poller;
pub mod search;
pub mod service;
pub mod triage;

pub use content::{
    ExtractArticleError, ExtractedArticle, extract_full_article, extract_plain_text, sanitize_html,
};
pub use db::{
    ClearEntriesError, CreateTriageRuleError, DeleteTriageRuleError, ListTriageRulesError,
    PreferencesError, PurgeFeedError, ReorderFoldersError, Store, StoreStatsError,
    UnmuteEntryError, UpdateEntryTriageError, UpdateTriageRuleError,
};
pub use discovery::{
    DiscoverFeedsError, DiscoveredFeed, discover_feeds, extract_html_feed_links,
    extract_youtube_channel_id, transform_known_platform_urls,
};
pub use domain::{
    ArticleUrl, ClassifierStatus, ClearEntriesStats, CompiledRegex, ConfidenceOutOfRangeError,
    ConfidenceScore, DeviceId, EmptySearchQueryError, EntryId, EntryIdentity, EntryUid, EventId,
    Feed, FeedId, FeedOverview, FeedTitle, FeedUpdate, FeedUrl, FilterState, Folder, FolderId,
    FolderName, FolderOverview, HlcClock, HlcTimestamp, MAX_RULE_PATTERN_CHARS, MAX_USERNAME_LEN,
    MatchField, NewEntry, NewFeed, NewTriageRule, ParseEntryUidError, ParseFeedTitleError,
    ParseFilterStateError, ParseFolderNameError, ParseHlcError, ParseIdError, ParseMatchFieldError,
    ParseReadFilterError, ParseReadingFontError, ParseRegexPatternError, ParseRulePatternError,
    ParseSortOrderError, ParseStreamViewModeError, ParseSyncEntityTypeError,
    ParseTriageActionError, ParseUrlError, ParseUsernameError, PollSuccess, PruneStats,
    PurgeFeedStats, ReadFilter, ReadState, ReadingFont, ReapplyTriageStats, RetentionPolicy,
    RulePattern, SanitizedHtml, SearchHit, SearchQuery, SessionWatermark, SidebarSummary,
    SortOrder, StoreStats, StreamEntry, StreamQuery, StreamScope, StreamViewMode, SyncEntityType,
    SyncEvent, SyncOp, TriageAction, TriageDecision, TriageMatcher, TriageRule, TriageRuleId,
    TriageRuleUpdate, UiPreferences, UnixMillis, Username,
};
pub use fetch::{
    BuildHttpClientError, FeedFetchOutcome, FeedFormat, FeedHttpClient, FeedHttpClientConfig,
    FetchFeedError, FetchPageError, FetchedFeed, FetchedPage, ParseFeedError, ParsedEntry,
    ParsedFeed, parse_feed,
};
pub use poller::{PollerConfig, compute_next_poll_at};
pub use service::{
    FetchFullTextError, ReaderService, ReapplyTriageError, RefreshAllError, RefreshFeedError,
    RefreshOutcome, RefreshStatus, SubscribeError, SubscribeOutcome,
};
pub use triage::{
    SemanticScoreError, SemanticScoreFuture, SemanticScorer, TriageEngine, TriageInput,
};
