//! Strongly-typed domain models and witness types for `ferss`.

pub mod ids;
pub mod models;
pub mod text;
pub mod time;
pub mod urls;

pub use ids::{
    DeviceId, EntryId, EntryIdentity, EntryUid, EventId, FeedId, FolderId, ParseEntryUidError,
    ParseIdError,
};
pub use models::{
    Feed, FeedOverview, FeedUpdate, Folder, FolderOverview, NewEntry, NewFeed,
    ParseReadFilterError, ParseSortOrderError, ParseStreamViewModeError, ParseSyncEntityTypeError,
    PollSuccess, PruneStats, ReadFilter, ReadState, RetentionPolicy, SearchHit, SessionWatermark,
    SidebarSummary, SortOrder, StreamEntry, StreamQuery, StreamScope, StreamViewMode,
    SyncEntityType, SyncEvent, SyncOp, UiPreferences,
};
pub use text::{
    EmptySearchQueryError, FeedTitle, FolderName, ParseFeedTitleError, ParseFolderNameError,
    SanitizedHtml, SearchQuery,
};
pub use time::{HlcClock, HlcTimestamp, ParseHlcError, UnixMillis};
pub use urls::{ArticleUrl, FeedUrl, ParseUrlError};
