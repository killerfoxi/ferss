//! Core domain types, storage, feed processing, and synchronization primitives for `ferss`.

pub mod cache;
pub mod content;
pub mod db;
pub mod discovery;
pub mod domain;
pub mod fetch;
pub mod poller;
pub mod search;
pub mod service;
pub mod triage;

pub use cache::{
    CachedArticle, CachedFeedFetch, DEFAULT_ARTICLE_CACHE_TTL, DEFAULT_FEED_CACHE_TTL,
    MAX_CACHED_ARTICLES, MAX_CACHED_FEEDS, MAX_FEED_CACHE_TTL, MIN_FEED_CACHE_TTL,
    SharedFetchCache,
};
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
    ConfidenceScore, DEFAULT_LOCAL_MODEL_ID, DeviceId, EmptySearchQueryError, EntryId,
    EntryIdentity, EntryUid, EventId, Feed, FeedId, FeedOverview, FeedTitle, FeedUpdate, FeedUrl,
    FilterState, Folder, FolderId, FolderName, FolderOverview, FullTextMode, HlcClock,
    HlcTimestamp, LocalDevicePreference, LocalMlConfig, MAX_RULE_PATTERN_CHARS, MAX_USERNAME_LEN,
    MatchField, ModelId, NewEntry, NewFeed, NewTriageRule, ParseEntryUidError, ParseFeedTitleError,
    ParseFilterStateError, ParseFolderNameError, ParseFullTextModeError, ParseHlcError,
    ParseIdError, ParseLocalDevicePreferenceError, ParseMatchFieldError, ParseModelIdError,
    ParseReadFilterError, ParseReadingFontError, ParseRegexPatternError, ParseRulePatternError,
    ParseSortOrderError, ParseStreamViewModeError, ParseSyncEntityTypeError,
    ParseTriageActionError, ParseUrlError, ParseUsernameError, PollSuccess, PruneStats,
    PurgeFeedStats, ReadFilter, ReadState, ReadingFont, ReapplyTriageStats, RetentionPolicy,
    RulePattern, SanitizedHtml, SearchHit, SearchQuery, SessionWatermark, SidebarSummary,
    SortOrder, StoreStats, StreamEntry, StreamQuery, StreamScope, StreamViewMode,
    SubscribeFailureKind, SubscribeJobId, SubscribeJobSnapshot, SubscribeJobStatus,
    SubscribeProgress, SubscribeStage, SyncEntityType, SyncEvent, SyncOp, TriageAction,
    TriageDecision, TriageEntryCandidate, TriageMatcher, TriageRule, TriageRuleId,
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
    RefreshJobStatus, RefreshOutcome, RefreshStatus, SubscribeError, SubscribeOutcome,
};
#[cfg(feature = "local-ml")]
pub use triage::{
    ActiveDevice, InitLocalMlError, ModernBertNliScorer, ProbeDeviceError, probe_device,
};
pub use triage::{
    DownloadModelError, InstalledModel, ListModelsError, MAX_SCORE_CACHE_ENTRIES, MODEL_FILES,
    SemanticScoreCache, SemanticScoreError, SemanticScoreFuture, SemanticScorer, TriageEngine,
    TriageInput, download_hf_model, download_model_from_base, is_model_installed,
    list_installed_models, model_dir_for,
};
