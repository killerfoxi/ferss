//! JSON and HTML-fragment API endpoints powering interactive UI controls.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use ferss_core::{
    EntryId, Feed, FeedId, FeedTitle, FeedUpdate, FeedUrl, Folder, FolderId, FolderName,
    FullTextMode, ReaderService, RefreshJobStatus, RefreshOutcome, RefreshStatus, SidebarSummary,
    StreamScope, SubscribeJobId, SubscribeJobSnapshot, SubscribeJobStatus, UiPreferences,
    UnixMillis,
};
use serde::{Deserialize, Deserializer, Serialize};

use crate::WebState;
use crate::error::{ApiError, WebError};
use crate::templates::stream;

use super::{NormalizedStreamOptions, load_stream_page, parse_scope_spec};

/// Request body for `POST /api/discover`.
#[derive(Debug, Deserialize)]
pub struct DiscoverRequest {
    /// User-supplied website or direct feed URL.
    pub url: String,
}

/// Discovered feed candidate returned by `POST /api/discover`.
#[derive(Debug, Serialize)]
pub struct DiscoverCandidateDto {
    /// Canonical feed URL.
    pub url: String,
    /// Discovered feed title.
    pub title: String,
    /// Display label for format (`"RSS"`, `"Atom"`, or `"JSON Feed"`).
    pub format: String,
}

/// Response body for `POST /api/discover`.
#[derive(Debug, Serialize)]
pub struct DiscoverResponse {
    /// Verified feed candidates.
    pub candidates: Vec<DiscoverCandidateDto>,
}

/// Discovers RSS, Atom, or JSON Feed candidates from a website or feed URL (`POST /api/discover`).
///
/// # Errors
/// Returns [`ApiError`] if the URL is invalid, unreachable, or exposes no feeds.
pub async fn discover(
    Extension(service): Extension<Arc<ReaderService>>,
    Json(body): Json<DiscoverRequest>,
) -> Result<Json<DiscoverResponse>, ApiError> {
    let candidates = service
        .discover_feeds(&body.url)
        .await?
        .into_iter()
        .map(|feed| DiscoverCandidateDto {
            url: feed.url.as_str().to_owned(),
            title: feed.title.as_str().to_owned(),
            format: feed.format.as_str().to_owned(),
        })
        .collect();
    Ok(Json(DiscoverResponse { candidates }))
}

/// Request body for `POST /api/feeds`.
#[derive(Debug, Deserialize)]
pub struct SubscribeFeedRequest {
    /// Canonical feed URL to subscribe to.
    pub url: String,
    /// Optional custom title override.
    pub custom_title: Option<String>,
    /// Optional folder ID.
    pub folder_id: Option<String>,
    /// Optional full-text extraction mode (`"manual"`, `"on_expand"`, or `"on_poll"`).
    pub full_text_mode: Option<String>,
    /// Legacy boolean toggle mapped to `on_poll` (`true`) or `manual` (`false`) when
    /// `full_text_mode` is omitted.
    pub fetch_full_text: Option<bool>,
}

/// JSON-serializable summary of a [`RefreshOutcome`].
#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RefreshOutcomeDto {
    /// Feed fetch succeeded and ingested new entries.
    Updated {
        /// Feed that was refreshed.
        feed_id: FeedId,
        /// New entries ingested.
        entries_added: usize,
        /// New entries with full text extracted.
        full_text_extracted: usize,
        /// Permanent redirect destination if updated.
        #[serde(skip_serializing_if = "Option::is_none")]
        redirected_to: Option<String>,
    },
    /// Feed returned `304 Not Modified`.
    NotModified {
        /// Feed that was refreshed.
        feed_id: FeedId,
        /// Permanent redirect destination if updated.
        #[serde(skip_serializing_if = "Option::is_none")]
        redirected_to: Option<String>,
    },
    /// Feed fetch or parse failed.
    Failed {
        /// Feed that was refreshed.
        feed_id: FeedId,
        /// Human-readable failure message.
        error: String,
        /// Next scheduled poll timestamp on failure.
        next_poll_at: UnixMillis,
    },
}

impl From<RefreshOutcome> for RefreshOutcomeDto {
    fn from(outcome: RefreshOutcome) -> Self {
        match outcome.status {
            RefreshStatus::Updated {
                entries_added,
                full_text_extracted,
                redirected_to,
            } => Self::Updated {
                feed_id: outcome.feed_id,
                entries_added,
                full_text_extracted,
                redirected_to: redirected_to.map(String::from),
            },
            RefreshStatus::NotModified { redirected_to } => Self::NotModified {
                feed_id: outcome.feed_id,
                redirected_to: redirected_to.map(String::from),
            },
            RefreshStatus::Failed {
                error,
                next_poll_at,
            } => Self::Failed {
                feed_id: outcome.feed_id,
                error,
                next_poll_at,
            },
        }
    }
}

/// Response body for `POST /api/feeds`.
#[derive(Debug, Serialize)]
pub struct SubscribeFeedResponse {
    /// Persisted feed subscription.
    pub feed: Feed,
    /// Number of entries added during the initial fetch.
    pub entries_added: usize,
    /// Detailed outcome of the initial refresh.
    pub refresh: RefreshOutcomeDto,
    /// URL to navigate to in the UI.
    pub redirect_url: String,
}

/// Subscribes to a feed and executes an immediate initial fetch (`POST /api/feeds`).
///
/// # Errors
/// Returns [`ApiError`] if the URL/folder ID is invalid, already subscribed, or persistence fails.
pub async fn subscribe_feed(
    Extension(service): Extension<Arc<ReaderService>>,
    Json(body): Json<SubscribeFeedRequest>,
) -> Result<(StatusCode, Json<SubscribeFeedResponse>), ApiError> {
    let url = FeedUrl::parse_user_input(&body.url)?;
    let custom_title = parse_optional_feed_title(body.custom_title.as_deref())?;
    let folder_id = parse_optional_folder_id(body.folder_id.as_deref())?;
    let full_text_mode = resolve_full_text_mode(
        body.full_text_mode.as_deref(),
        body.fetch_full_text,
        FullTextMode::Manual,
    )?;

    let outcome = service
        .subscribe(url, custom_title, folder_id, full_text_mode)
        .await?;
    let entries_added = match &outcome.refresh.status {
        RefreshStatus::Updated { entries_added, .. } => *entries_added,
        RefreshStatus::NotModified { .. } | RefreshStatus::Failed { .. } => 0,
    };
    let redirect_url = format!("/stream/feed/{}", outcome.feed.id);
    Ok((
        StatusCode::CREATED,
        Json(SubscribeFeedResponse {
            feed: outcome.feed,
            entries_added,
            refresh: RefreshOutcomeDto::from(outcome.refresh),
            redirect_url,
        }),
    ))
}

/// Response body for `POST /api/feeds/subscribe` and `GET /api/feeds/subscribe/{id}`.
#[derive(Debug, Serialize)]
pub struct SubscribeJobResponse {
    /// Identifier of the background subscribe job.
    pub job_id: SubscribeJobId,
    /// Current status and progress payload.
    pub status: SubscribeJobStatus,
    /// URL to navigate to once the subscription finishes.
    pub redirect_url: Option<String>,
}

impl From<SubscribeJobSnapshot> for SubscribeJobResponse {
    fn from(snapshot: SubscribeJobSnapshot) -> Self {
        let redirect_url = match &snapshot.status {
            SubscribeJobStatus::Completed { feed, .. } => Some(format!("/stream/feed/{}", feed.id)),
            SubscribeJobStatus::Running { .. } | SubscribeJobStatus::Failed { .. } => None,
        };
        Self {
            job_id: snapshot.job_id,
            status: snapshot.status,
            redirect_url,
        }
    }
}

/// Starts an asynchronous feed subscription job (`POST /api/feeds/subscribe`).
///
/// Validates input upfront (`400 Bad Request` on invalid fields) and returns `202 Accepted`
/// immediately so clients can poll `GET /api/feeds/subscribe/{id}` for live progress.
///
/// # Errors
/// Returns [`ApiError`] if the URL, title, folder ID, or full-text mode is invalid.
pub async fn start_subscribe_job(
    Extension(service): Extension<Arc<ReaderService>>,
    Json(body): Json<SubscribeFeedRequest>,
) -> Result<(StatusCode, Json<SubscribeJobResponse>), ApiError> {
    let url = FeedUrl::parse_user_input(&body.url)?;
    let custom_title = parse_optional_feed_title(body.custom_title.as_deref())?;
    let folder_id = parse_optional_folder_id(body.folder_id.as_deref())?;
    let full_text_mode = resolve_full_text_mode(
        body.full_text_mode.as_deref(),
        body.fetch_full_text,
        FullTextMode::Manual,
    )?;

    let snapshot = service.start_subscribe_job(url, custom_title, folder_id, full_text_mode);
    Ok((
        StatusCode::ACCEPTED,
        Json(SubscribeJobResponse::from(snapshot)),
    ))
}

/// Reports live progress and completion status for a subscribe job (`GET /api/feeds/subscribe/{id}`).
///
/// # Errors
/// Returns [`ApiError`] if `id` is malformed (`400`) or the job is unknown or expired (`404`).
pub async fn subscribe_job_status(
    Extension(service): Extension<Arc<ReaderService>>,
    Path(raw_id): Path<String>,
) -> Result<Json<SubscribeJobResponse>, ApiError> {
    let job_id: SubscribeJobId = raw_id.parse().map_err(WebError::from)?;
    let snapshot = service
        .subscribe_job_status(job_id)
        .ok_or_else(|| WebError::not_found(format!("subscribe job {job_id} not found")))?;
    Ok(Json(SubscribeJobResponse::from(snapshot)))
}

/// Three-state JSON patch field distinguishing omitted keys, explicit `null`, and values.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum PatchField<T> {
    /// Key was omitted; keep existing stored value.
    #[default]
    Unchanged,
    /// Key was explicitly set to `null`; clear stored value.
    Clear,
    /// Key was set to a concrete value.
    Set(T),
}

/// Request body for `PATCH /api/feeds/{id}`.
#[derive(Debug, Deserialize)]
pub struct UpdateFeedRequest {
    /// Optional custom title override (omit to keep, `null` or `""` to clear).
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    pub custom_title: PatchField<String>,
    /// Optional folder ID (omit to keep, `null` or `""` to uncategorize).
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    pub folder_id: PatchField<String>,
    /// Optional full-text extraction mode (`"manual"`, `"on_expand"`, or `"on_poll"`).
    pub full_text_mode: Option<String>,
    /// Legacy boolean toggle mapped to `on_poll` (`true`) or `manual` (`false`) when
    /// `full_text_mode` is omitted.
    pub fetch_full_text: Option<bool>,
}

/// Response body for `PATCH /api/feeds/{id}`.
#[derive(Debug, Serialize)]
pub struct FeedResponse {
    /// Updated feed metadata.
    pub feed: Feed,
    /// Updated sidebar summary counts reflecting folder assignment changes.
    pub counts: SidebarSummary,
}

/// Updates feed display title, folder assignment, or auto full-text setting (`PATCH /api/feeds/{id}`).
///
/// # Errors
/// Returns [`ApiError`] if IDs are invalid, the feed/folder is missing, or persistence fails.
pub async fn update_feed(
    Extension(service): Extension<Arc<ReaderService>>,
    Path(raw_id): Path<String>,
    Json(body): Json<UpdateFeedRequest>,
) -> Result<Json<FeedResponse>, ApiError> {
    let feed_id: FeedId = raw_id.parse().map_err(WebError::from)?;
    let existing = service
        .store()
        .feed(feed_id)
        .await?
        .ok_or_else(|| WebError::not_found(format!("feed {feed_id} not found")))?;

    let custom_title = match body.custom_title {
        PatchField::Set(raw) => parse_optional_feed_title(Some(&raw))?,
        PatchField::Clear => None,
        PatchField::Unchanged => existing.custom_title,
    };
    let folder_id = match body.folder_id {
        PatchField::Set(raw) => parse_optional_folder_id(Some(&raw))?,
        PatchField::Clear => None,
        PatchField::Unchanged => existing.folder_id,
    };
    let full_text_mode = resolve_full_text_mode(
        body.full_text_mode.as_deref(),
        body.fetch_full_text,
        existing.full_text_mode,
    )?;

    let feed = service
        .store()
        .update_feed(
            feed_id,
            FeedUpdate {
                custom_title,
                folder_id,
                full_text_mode,
            },
            UnixMillis::now(),
        )
        .await?;
    let counts = service.store().sidebar_summary().await?;
    Ok(Json(FeedResponse { feed, counts }))
}

fn resolve_full_text_mode(
    raw_mode: Option<&str>,
    legacy_flag: Option<bool>,
    default: FullTextMode,
) -> Result<FullTextMode, WebError> {
    if let Some(raw) = raw_mode {
        return raw.parse::<FullTextMode>().map_err(WebError::from);
    }
    Ok(match legacy_flag {
        Some(true) => FullTextMode::OnPoll,
        Some(false) => FullTextMode::Manual,
        None => default,
    })
}

/// Response body for `DELETE /api/feeds/{id}` and `DELETE /api/folders/{id}`.
#[derive(Debug, Serialize)]
pub struct DeletedResponse {
    /// Always `true`.
    pub deleted: bool,
    /// Deleted resource identifier.
    pub id: String,
    /// Updated sidebar summary counts after deletion.
    pub counts: SidebarSummary,
}

/// Unsubscribes from a feed (`DELETE /api/feeds/{id}`).
///
/// # Errors
/// Returns [`ApiError`] if `id` is invalid, the feed is missing, or persistence fails.
pub async fn delete_feed(
    Extension(service): Extension<Arc<ReaderService>>,
    Path(raw_id): Path<String>,
) -> Result<Json<DeletedResponse>, ApiError> {
    let feed_id: FeedId = raw_id.parse().map_err(WebError::from)?;
    service
        .store()
        .unsubscribe_feed(feed_id, UnixMillis::now())
        .await?;
    let counts = service.store().sidebar_summary().await?;
    Ok(Json(DeletedResponse {
        deleted: true,
        id: feed_id.to_string(),
        counts,
    }))
}

/// Response body for `POST /api/feeds/{id}/refresh`.
#[derive(Debug, Serialize)]
pub struct RefreshFeedResponse {
    /// Single feed refresh outcome.
    pub outcome: RefreshOutcomeDto,
    /// Refreshed sidebar summary counts.
    pub counts: SidebarSummary,
}

/// Triggers an immediate refresh of a single feed (`POST /api/feeds/{id}/refresh`).
///
/// # Errors
/// Returns [`ApiError`] if `id` is invalid, the feed is missing, or persistence fails.
pub async fn refresh_feed(
    Extension(service): Extension<Arc<ReaderService>>,
    Path(raw_id): Path<String>,
) -> Result<Json<RefreshFeedResponse>, ApiError> {
    let feed_id: FeedId = raw_id.parse().map_err(WebError::from)?;
    let outcome = service.refresh_feed(feed_id).await?;
    let counts = service.store().sidebar_summary().await?;
    Ok(Json(RefreshFeedResponse {
        outcome: RefreshOutcomeDto::from(outcome),
        counts,
    }))
}

/// Response body for `POST /api/refresh` and `GET /api/refresh/status`.
#[derive(Debug, Serialize)]
pub struct RefreshStatusResponse {
    /// Current state of the background refresh-all job.
    pub status: RefreshJobStatus,
    /// Latest sidebar summary counts.
    pub counts: SidebarSummary,
}

/// Starts an asynchronous refresh of all active feeds (`POST /api/refresh`).
///
/// Returns `202 Accepted` immediately so clients never block waiting for upstream fetches or
/// local ML triage. Poll `GET /api/refresh/status` for completion and updated counts.
///
/// # Errors
/// Returns [`ApiError`] if reading sidebar counts fails.
pub async fn refresh_all(
    Extension(service): Extension<Arc<ReaderService>>,
) -> Result<(StatusCode, Json<RefreshStatusResponse>), ApiError> {
    let status = service.start_refresh_all();
    let counts = service.store().sidebar_summary().await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(RefreshStatusResponse { status, counts }),
    ))
}

/// Reports the status of the latest asynchronous refresh-all job (`GET /api/refresh/status`).
///
/// # Errors
/// Returns [`ApiError`] if reading sidebar counts fails.
pub async fn refresh_status(
    Extension(service): Extension<Arc<ReaderService>>,
) -> Result<Json<RefreshStatusResponse>, ApiError> {
    let status = service.refresh_status();
    let counts = service.store().sidebar_summary().await?;
    Ok(Json(RefreshStatusResponse { status, counts }))
}

/// Request body for `POST /api/folders` and `PATCH /api/folders/{id}`.
#[derive(Debug, Deserialize)]
pub struct FolderNameRequest {
    /// Folder display name.
    pub name: String,
}

/// Response body for `POST /api/folders` and `PATCH /api/folders/{id}`.
#[derive(Debug, Serialize)]
pub struct FolderResponse {
    /// Created or updated folder metadata.
    pub folder: Folder,
}

/// Creates a new folder (`POST /api/folders`).
///
/// # Errors
/// Returns [`ApiError`] if the name is invalid, already exists, or persistence fails.
pub async fn create_folder(
    Extension(service): Extension<Arc<ReaderService>>,
    Json(body): Json<FolderNameRequest>,
) -> Result<(StatusCode, Json<FolderResponse>), ApiError> {
    let name = FolderName::parse(&body.name)?;
    let folder = service
        .store()
        .create_folder(name, UnixMillis::now())
        .await?;
    Ok((StatusCode::CREATED, Json(FolderResponse { folder })))
}

/// Renames an existing folder (`PATCH /api/folders/{id}`).
///
/// # Errors
/// Returns [`ApiError`] if the ID/name is invalid, missing, duplicates another folder, or fails.
pub async fn rename_folder(
    Extension(service): Extension<Arc<ReaderService>>,
    Path(raw_id): Path<String>,
    Json(body): Json<FolderNameRequest>,
) -> Result<Json<FolderResponse>, ApiError> {
    let folder_id: FolderId = raw_id.parse().map_err(WebError::from)?;
    let name = FolderName::parse(&body.name)?;
    service
        .store()
        .rename_folder(folder_id, name, UnixMillis::now())
        .await?;
    let folder = service
        .store()
        .folder(folder_id)
        .await?
        .ok_or_else(|| WebError::not_found(format!("folder {folder_id} not found")))?;
    Ok(Json(FolderResponse { folder }))
}

/// Soft-deletes a folder and moves its feeds to Uncategorized (`DELETE /api/folders/{id}`).
///
/// # Errors
/// Returns [`ApiError`] if `id` is invalid, the folder is missing, or persistence fails.
pub async fn delete_folder(
    Extension(service): Extension<Arc<ReaderService>>,
    Path(raw_id): Path<String>,
) -> Result<Json<DeletedResponse>, ApiError> {
    let folder_id: FolderId = raw_id.parse().map_err(WebError::from)?;
    service
        .store()
        .delete_folder(folder_id, UnixMillis::now())
        .await?;
    let counts = service.store().sidebar_summary().await?;
    Ok(Json(DeletedResponse {
        deleted: true,
        id: folder_id.to_string(),
        counts,
    }))
}

/// Request body for `POST /api/folders/reorder`.
#[derive(Debug, Deserialize)]
pub struct ReorderFoldersRequest {
    /// Ordered list of active folder IDs.
    pub folder_ids: Vec<String>,
}

/// Response body for `POST /api/folders/reorder`.
#[derive(Debug, Serialize)]
pub struct ReorderFoldersResponse {
    /// Updated sidebar summary reflecting the new folder order.
    pub counts: SidebarSummary,
}

/// Persists a new display order for sidebar folders (`POST /api/folders/reorder`).
///
/// # Errors
/// Returns [`ApiError`] if any ID is invalid, duplicated, missing, or persistence fails.
pub async fn reorder_folders(
    Extension(service): Extension<Arc<ReaderService>>,
    Json(body): Json<ReorderFoldersRequest>,
) -> Result<Json<ReorderFoldersResponse>, ApiError> {
    let folder_ids = body
        .folder_ids
        .into_iter()
        .map(|raw| raw.parse::<FolderId>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(WebError::from)?;
    service
        .store()
        .reorder_folders(&folder_ids, UnixMillis::now())
        .await?;
    let counts = service.store().sidebar_summary().await?;
    Ok(Json(ReorderFoldersResponse { counts }))
}

/// Request body for `POST /api/entries/read`.
#[derive(Debug, Deserialize)]
pub struct SetEntriesReadRequest {
    /// Target entry IDs.
    pub entry_ids: Vec<EntryId>,
    /// Desired read state (`true` = read, `false` = unread).
    pub is_read: bool,
}

/// Response body for `POST /api/entries/read`.
#[derive(Debug, Serialize)]
pub struct SetEntriesReadResponse {
    /// Number of requested entry IDs processed.
    pub updated: usize,
    /// Resulting read state applied.
    pub is_read: bool,
    /// Updated sidebar unread/new counts.
    pub counts: SidebarSummary,
}

/// Sets read/unread state on a batch of entries (`POST /api/entries/read`).
///
/// # Errors
/// Returns [`ApiError`] if updating entries or recomputing counts fails.
pub async fn set_entries_read(
    Extension(service): Extension<Arc<ReaderService>>,
    Json(body): Json<SetEntriesReadRequest>,
) -> Result<Json<SetEntriesReadResponse>, ApiError> {
    let updated = body.entry_ids.len();
    service
        .store()
        .set_entries_read(&body.entry_ids, body.is_read, UnixMillis::now())
        .await?;
    let counts = service.store().sidebar_summary().await?;
    Ok(Json(SetEntriesReadResponse {
        updated,
        is_read: body.is_read,
        counts,
    }))
}

/// Request body for `POST /api/stream/mark-all-read`.
#[derive(Debug, Deserialize)]
pub struct MarkAllReadRequest {
    /// Stream scope (`"all"`, `"folder:<id>"`, or `"feed:<id>"`).
    pub scope: String,
    /// Snapshot upper bound (`fetched_at <= fetched_at_lte`) protecting newly fetched items.
    pub fetched_at_lte: i64,
}

/// Response body for `POST /api/stream/mark-all-read`.
#[derive(Debug, Serialize)]
pub struct MarkAllReadResponse {
    /// Entry IDs transitioned to read (enables instant Undo).
    pub affected_entry_ids: Vec<EntryId>,
    /// Updated sidebar unread/new counts.
    pub counts: SidebarSummary,
}

/// Marks all unread entries within `scope` up to `fetched_at_lte` as read (`POST /api/stream/mark-all-read`).
///
/// # Errors
/// Returns [`ApiError`] if the scope is malformed or database persistence fails.
pub async fn mark_all_read(
    Extension(service): Extension<Arc<ReaderService>>,
    Json(body): Json<MarkAllReadRequest>,
) -> Result<Json<MarkAllReadResponse>, ApiError> {
    let scope = parse_scope_spec(&body.scope)?;
    let fetched_at_lte = UnixMillis::from_millis(body.fetched_at_lte);
    let affected_entry_ids = service
        .store()
        .mark_all_read(scope, fetched_at_lte, UnixMillis::now())
        .await?;
    let counts = service.store().sidebar_summary().await?;
    Ok(Json(MarkAllReadResponse {
        affected_entry_ids,
        counts,
    }))
}

/// Response body for `POST /api/entries/{id}/full-text`.
#[derive(Debug, Serialize)]
pub struct FullTextResponse {
    /// Entry identifier.
    pub entry_id: EntryId,
    /// Sanitized Readability HTML body.
    pub full_text_html: String,
    /// Extracted plain text (used for snippets and Tantivy FTS).
    pub plain_text: String,
}

/// Fetches, extracts, sanitizes, and caches full article text (`POST /api/entries/{id}/full-text`).
///
/// # Errors
/// Returns [`ApiError`] if the entry is missing, has no URL, or upstream extraction fails.
pub async fn fetch_full_text(
    Extension(service): Extension<Arc<ReaderService>>,
    Path(raw_id): Path<String>,
) -> Result<Json<FullTextResponse>, ApiError> {
    let entry_id: EntryId = raw_id.parse().map_err(WebError::from)?;
    let entry = service.fetch_entry_full_text(entry_id).await?;
    let full_text_html = entry
        .full_text_html
        .as_ref()
        .map_or_else(String::new, |html| html.as_str().to_owned());
    Ok(Json(FullTextResponse {
        entry_id: entry.id,
        full_text_html,
        plain_text: entry.plain_text,
    }))
}

/// Query parameters for `GET /api/stream/entries`.
///
/// Fields are kept flat because `serde_urlencoded` cannot deserialize `#[serde(flatten)]`
/// alongside integer query parameters.
#[derive(Debug, Default, Deserialize)]
pub struct StreamEntriesParams {
    /// Scope token (`"all"`, `"folder:<id>"`, or `"feed:<id>"`).
    pub scope: Option<String>,
    /// Display mode (`"expanded"` or `"list"`).
    pub view: Option<String>,
    /// Read filter (`"unread"` or `"all"`).
    pub filter: Option<String>,
    /// Sort order (`"newest"` or `"oldest"`).
    pub sort: Option<String>,
    /// Row offset for pagination.
    pub offset: Option<u32>,
}

/// Response body for `GET /api/stream/entries`.
#[derive(Debug, Serialize)]
pub struct StreamEntriesResponse {
    /// Server-rendered HTML fragment of `<article class="entry">` elements.
    pub html: String,
    /// Whether additional entries exist after this page.
    pub has_more: bool,
    /// Next offset to fetch if `has_more` is `true`.
    pub next_offset: u32,
    /// Number of entries included in `html`.
    pub count: usize,
}

/// Returns the next page of stream entries as a rendered HTML fragment (`GET /api/stream/entries`).
///
/// # Errors
/// Returns [`ApiError`] if the scope is malformed or querying entries fails.
pub async fn stream_entries(
    State(state): State<Arc<WebState>>,
    Extension(service): Extension<Arc<ReaderService>>,
    Query(params): Query<StreamEntriesParams>,
) -> Result<Json<StreamEntriesResponse>, ApiError> {
    let scope = params
        .scope
        .as_deref()
        .map_or(Ok(StreamScope::All), parse_scope_spec)?;
    let defaults = service.store().ui_preferences().await?;
    let options = NormalizedStreamOptions::from_raw_with_defaults(
        params.view.as_deref(),
        params.filter.as_deref(),
        params.sort.as_deref(),
        params.offset,
        defaults,
    );
    let page = load_stream_page(&service, state.config().page_size, scope, options).await?;
    let count = page.entries.len();
    let html = stream::render_entries_fragment(&page.entries, options.view, UnixMillis::now())
        .into_string();
    Ok(Json(StreamEntriesResponse {
        html,
        has_more: page.has_more,
        next_offset: page.next_offset,
        count,
    }))
}

/// Response body for `POST /api/session/clear-new`.
#[derive(Debug, Serialize)]
pub struct ClearNewResponse {
    /// Always `true`.
    pub cleared: bool,
    /// Updated sidebar counts reflecting zero new markers.
    pub counts: SidebarSummary,
}

/// Clears all "New since last visit" markers (`POST /api/session/clear-new`).
///
/// # Errors
/// Returns [`ApiError`] if updating the session watermark or recomputing counts fails.
pub async fn clear_new(
    Extension(service): Extension<Arc<ReaderService>>,
) -> Result<Json<ClearNewResponse>, ApiError> {
    service.store().clear_new_markers(UnixMillis::now()).await?;
    let counts = service.store().sidebar_summary().await?;
    Ok(Json(ClearNewResponse {
        cleared: true,
        counts,
    }))
}

/// Returns persisted UI reading preferences (`GET /api/settings`).
///
/// # Errors
/// Returns [`ApiError`] if reading preferences from the store fails.
pub async fn settings(
    Extension(service): Extension<Arc<ReaderService>>,
) -> Result<Json<UiPreferences>, ApiError> {
    Ok(Json(service.store().ui_preferences().await?))
}

/// Saves persisted UI reading preferences (`POST /api/settings`).
///
/// # Errors
/// Returns [`ApiError`] if persisting preferences fails.
pub async fn update_settings(
    Extension(service): Extension<Arc<ReaderService>>,
    Json(body): Json<UiPreferences>,
) -> Result<Json<UiPreferences>, ApiError> {
    Ok(Json(service.store().save_ui_preferences(body).await?))
}

fn parse_optional_feed_title(raw: Option<&str>) -> Result<Option<FeedTitle>, WebError> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(value) => FeedTitle::parse(value).map(Some).map_err(Into::into),
    }
}

fn parse_optional_folder_id(raw: Option<&str>) -> Result<Option<FolderId>, WebError> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(value) => value.parse::<FolderId>().map(Some).map_err(Into::into),
    }
}

/// Distinguishes omitted JSON keys (`Unchanged`) from explicit `null` (`Clear`) and values.
pub(super) fn deserialize_patch_field<'de, D>(
    deserializer: D,
) -> Result<PatchField<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.map_or(PatchField::Clear, PatchField::Set))
}
