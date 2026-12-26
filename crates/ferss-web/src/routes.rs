//! HTTP route handlers and shared query-parameter parsing helpers.

pub mod api;
pub mod assets;
pub mod auth;
pub mod pages;

use ferss_core::{
    FeedId, FolderId, ReadFilter, SortOrder, StreamEntry, StreamQuery, StreamScope, StreamViewMode,
};
use serde::Deserialize;

use crate::WebState;
use crate::error::WebError;

/// Parsed query options controlling stream rendering and pagination.
#[derive(Debug, Default, Deserialize)]
pub struct StreamParams {
    /// Display mode: `"expanded"` (default) or `"list"`.
    pub view: Option<String>,
    /// Read filter: `"unread"` (default) or `"all"`.
    pub filter: Option<String>,
    /// Sort order: `"newest"` (default) or `"oldest"`.
    pub sort: Option<String>,
    /// Pagination offset (`0` by default).
    pub offset: Option<u32>,
}

/// Normalized stream query options after applying defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NormalizedStreamOptions {
    /// Expanded vs List mode.
    pub view: StreamViewMode,
    /// Unread-only vs All entries.
    pub filter: ReadFilter,
    /// Newest-first vs Oldest-first.
    pub sort: SortOrder,
    /// Row offset for pagination.
    pub offset: u32,
}

impl NormalizedStreamOptions {
    /// Normalizes raw optional query-string values using standard stream defaults.
    #[must_use]
    pub fn from_raw(
        view: Option<&str>,
        filter: Option<&str>,
        sort: Option<&str>,
        offset: Option<u32>,
    ) -> Self {
        Self {
            view: parse_view_mode(view),
            filter: parse_read_filter(filter, ReadFilter::UnreadOnly),
            sort: parse_sort_order(sort),
            offset: offset.unwrap_or(0),
        }
    }
}

impl From<StreamParams> for NormalizedStreamOptions {
    fn from(params: StreamParams) -> Self {
        Self::from_raw(
            params.view.as_deref(),
            params.filter.as_deref(),
            params.sort.as_deref(),
            params.offset,
        )
    }
}

/// Parses a view-mode query string (`"list"` or default `"expanded"`).
#[must_use]
pub fn parse_view_mode(raw: Option<&str>) -> StreamViewMode {
    match raw.map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("list") => StreamViewMode::List,
        _ => StreamViewMode::Expanded,
    }
}

/// Parses a read-filter query string with an explicit default.
#[must_use]
pub fn parse_read_filter(raw: Option<&str>, default: ReadFilter) -> ReadFilter {
    match raw.map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("unread") => ReadFilter::UnreadOnly,
        Some(s) if s.eq_ignore_ascii_case("all") => ReadFilter::All,
        _ => default,
    }
}

/// Parses a sort-order query string (`"oldest"` or default `"newest"`).
#[must_use]
pub fn parse_sort_order(raw: Option<&str>) -> SortOrder {
    match raw.map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("oldest") => SortOrder::OldestFirst,
        _ => SortOrder::NewestFirst,
    }
}

/// Single paginated slice of stream entries with lookahead metadata.
#[derive(Debug)]
pub struct StreamPageData {
    /// Entries for the requested page.
    pub entries: Vec<StreamEntry>,
    /// Whether additional entries exist beyond this page.
    pub has_more: bool,
    /// Offset to request for the following page.
    pub next_offset: u32,
}

/// Fetches a single paginated slice of entries for `scope` using lookahead to compute `has_more`.
///
/// # Errors
/// Returns [`WebError`] if querying the store fails.
pub async fn load_stream_page(
    state: &WebState,
    scope: StreamScope,
    options: NormalizedStreamOptions,
) -> Result<StreamPageData, WebError> {
    let page_size = state.config().page_size.max(1);
    let mut entries = state
        .store()
        .query_stream(StreamQuery {
            scope,
            read_filter: options.filter,
            sort: options.sort,
            limit: page_size.saturating_add(1),
            offset: options.offset,
        })
        .await?;

    let limit_usize = usize::try_from(page_size).unwrap_or(usize::MAX);
    let has_more = entries.len() > limit_usize;
    if has_more {
        entries.truncate(limit_usize);
    }
    Ok(StreamPageData {
        entries,
        has_more,
        next_offset: options.offset.saturating_add(page_size),
    })
}

/// Parses a scope descriptor such as `"all"`, `"folder:<uuid>"`, or `"feed:<uuid>"`.
///
/// # Errors
/// Returns [`WebError::BadRequest`] if the scope syntax or embedded UUID is invalid.
pub fn parse_scope_spec(raw: &str) -> Result<StreamScope, WebError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        return Ok(StreamScope::All);
    }
    if let Some(id_str) = trimmed.strip_prefix("folder:") {
        let folder_id: FolderId = id_str.parse().map_err(|err| {
            WebError::bad_request(format!("invalid folder ID in scope '{trimmed}': {err}"))
        })?;
        return Ok(StreamScope::Folder(folder_id));
    }
    if let Some(id_str) = trimmed.strip_prefix("feed:") {
        let feed_id: FeedId = id_str.parse().map_err(|err| {
            WebError::bad_request(format!("invalid feed ID in scope '{trimmed}': {err}"))
        })?;
        return Ok(StreamScope::Feed(feed_id));
    }
    Err(WebError::bad_request(format!(
        "unknown stream scope '{trimmed}'; expected 'all', 'folder:<id>', or 'feed:<id>'"
    )))
}
