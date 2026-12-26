//! Core domain types, storage, feed processing, and synchronization primitives for `ferss`.

pub mod db;
pub mod domain;
pub mod search;

pub use db::Store;
pub use domain::{
    ArticleUrl, DeviceId, EmptySearchQueryError, EntryId, EntryIdentity, EntryUid, EventId, Feed,
    FeedId, FeedOverview, FeedTitle, FeedUpdate, FeedUrl, Folder, FolderId, FolderName,
    FolderOverview, HlcClock, HlcTimestamp, NewEntry, NewFeed, ParseEntryUidError,
    ParseFeedTitleError, ParseFolderNameError, ParseHlcError, ParseIdError,
    ParseSyncEntityTypeError, ParseUrlError, PollSuccess, PruneStats, ReadFilter, ReadState,
    RetentionPolicy, SanitizedHtml, SearchHit, SearchQuery, SessionWatermark, SidebarSummary,
    SortOrder, StreamEntry, StreamQuery, StreamScope, StreamViewMode, SyncEntityType, SyncEvent,
    SyncOp, UnixMillis,
};
