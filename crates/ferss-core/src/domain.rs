//! Strongly-typed domain models and witness types for `ferss`.

pub mod ids;
pub mod models;
pub mod text;
pub mod time;
pub mod triage;
pub mod urls;

pub use ids::{
    DeviceId, EntryId, EntryIdentity, EntryUid, EventId, FeedId, FolderId, ParseEntryUidError,
    ParseIdError, SubscribeJobId, TriageRuleId,
};
pub use models::{
    ClearEntriesStats, Feed, FeedOverview, FeedUpdate, Folder, FolderOverview, FullTextMode,
    NewEntry, NewFeed, ParseFullTextModeError, ParseReadFilterError, ParseReadingFontError,
    ParseSortOrderError, ParseStreamViewModeError, ParseSyncEntityTypeError, PollSuccess,
    PruneStats, PurgeFeedStats, ReadFilter, ReadState, ReadingFont, RetentionPolicy, SearchHit,
    SessionWatermark, SidebarSummary, SortOrder, StoreStats, StreamEntry, StreamQuery, StreamScope,
    StreamViewMode, SubscribeFailureKind, SubscribeJobSnapshot, SubscribeJobStatus,
    SubscribeProgress, SubscribeStage, SyncEntityType, SyncEvent, SyncOp, UiPreferences,
};
pub use text::{
    EmptySearchQueryError, FeedTitle, FolderName, MAX_USERNAME_LEN, ParseFeedTitleError,
    ParseFolderNameError, ParseUsernameError, SanitizedHtml, SearchQuery, Username,
};
pub use time::{HlcClock, HlcTimestamp, ParseHlcError, UnixMillis};
pub use triage::{
    ClassifierStatus, CompiledRegex, ConfidenceOutOfRangeError, ConfidenceScore,
    DEFAULT_LOCAL_MODEL_ID, FilterState, LocalDevicePreference, LocalMlConfig,
    MAX_RULE_PATTERN_CHARS, MatchField, ModelId, NewTriageRule, ParseFilterStateError,
    ParseLocalDevicePreferenceError, ParseMatchFieldError, ParseModelIdError,
    ParseRegexPatternError, ParseRulePatternError, ParseTriageActionError, ReapplyTriageStats,
    RulePattern, TriageAction, TriageDecision, TriageEntryCandidate, TriageMatcher, TriageRule,
    TriageRuleUpdate,
};
pub use urls::{ArticleUrl, FeedUrl, ParseUrlError};
