//! Core domain types, storage, feed processing, and synchronization primitives for `ferss`.

pub mod content;
pub mod db;
pub mod discovery;
pub mod domain;
pub mod fetch;
pub mod poller;
pub mod search;
pub mod service;

pub use content::{
    ExtractArticleError, ExtractedArticle, extract_full_article, extract_plain_text, sanitize_html,
};
pub use db::{
    ClearEntriesError, PreferencesError, PurgeFeedError, ReorderFoldersError, Store,
    StoreStatsError,
};
pub use discovery::{
    DiscoverFeedsError, DiscoveredFeed, discover_feeds, extract_html_feed_links,
    extract_youtube_channel_id, transform_known_platform_urls,
};
pub use domain::{
    ArticleUrl, ClearEntriesStats, DeviceId, EmptySearchQueryError, EntryId, EntryIdentity,
    EntryUid, EventId, Feed, FeedId, FeedOverview, FeedTitle, FeedUpdate, FeedUrl, Folder,
    FolderId, FolderName, FolderOverview, HlcClock, HlcTimestamp, MAX_USERNAME_LEN, NewEntry,
    NewFeed, ParseEntryUidError, ParseFeedTitleError, ParseFolderNameError, ParseHlcError,
    ParseIdError, ParseReadFilterError, ParseReadingFontError, ParseSortOrderError,
    ParseStreamViewModeError, ParseSyncEntityTypeError, ParseUrlError, ParseUsernameError,
    PollSuccess, PruneStats, PurgeFeedStats, ReadFilter, ReadState, ReadingFont, RetentionPolicy,
    SanitizedHtml, SearchHit, SearchQuery, SessionWatermark, SidebarSummary, SortOrder, StoreStats,
    StreamEntry, StreamQuery, StreamScope, StreamViewMode, SyncEntityType, SyncEvent, SyncOp,
    UiPreferences, UnixMillis, Username,
};
pub use fetch::{
    BuildHttpClientError, FeedFetchOutcome, FeedFormat, FeedHttpClient, FeedHttpClientConfig,
    FetchFeedError, FetchPageError, FetchedFeed, FetchedPage, ParseFeedError, ParsedEntry,
    ParsedFeed, parse_feed,
};
pub use poller::{PollerConfig, compute_next_poll_at};
pub use service::{
    FetchFullTextError, ReaderService, RefreshAllError, RefreshFeedError, RefreshOutcome,
    RefreshStatus, SubscribeError, SubscribeOutcome,
};
