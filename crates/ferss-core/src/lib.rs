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
pub use db::{PreferencesError, ReorderFoldersError, Store};
pub use discovery::{
    DiscoverFeedsError, DiscoveredFeed, discover_feeds, extract_html_feed_links,
    extract_youtube_channel_id, transform_known_platform_urls,
};
pub use domain::{
    ArticleUrl, DeviceId, EmptySearchQueryError, EntryId, EntryIdentity, EntryUid, EventId, Feed,
    FeedId, FeedOverview, FeedTitle, FeedUpdate, FeedUrl, Folder, FolderId, FolderName,
    FolderOverview, HlcClock, HlcTimestamp, NewEntry, NewFeed, ParseEntryUidError,
    ParseFeedTitleError, ParseFolderNameError, ParseHlcError, ParseIdError, ParseReadFilterError,
    ParseSortOrderError, ParseStreamViewModeError, ParseSyncEntityTypeError, ParseUrlError,
    PollSuccess, PruneStats, ReadFilter, ReadState, RetentionPolicy, SanitizedHtml, SearchHit,
    SearchQuery, SessionWatermark, SidebarSummary, SortOrder, StreamEntry, StreamQuery,
    StreamScope, StreamViewMode, SyncEntityType, SyncEvent, SyncOp, UiPreferences, UnixMillis,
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
