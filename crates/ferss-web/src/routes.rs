//! HTTP route handlers and shared query-parameter parsing helpers.

pub mod admin;
pub mod api;
pub mod assets;
pub mod auth;
pub mod pages;
pub mod triage;

use std::str::FromStr;

use ferss_core::{
    FeedId, FolderId, ReadFilter, ReaderService, SortOrder, StreamEntry, StreamQuery, StreamScope,
    StreamViewMode, UiPreferences,
};
use serde::Deserialize;

use crate::error::WebError;

/// Parsed query options controlling stream rendering and pagination.
#[derive(Debug, Default, Deserialize)]
pub struct StreamParams {
    /// Display mode: `"expanded"` or `"list"` (falls back to saved default).
    pub view: Option<String>,
    /// Read filter: `"unread"` or `"all"` (falls back to saved default).
    pub filter: Option<String>,
    /// Sort order: `"newest"` or `"oldest"` (falls back to saved default).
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
    /// Normalizes raw optional query-string values, falling back to `defaults`.
    #[must_use]
    pub fn from_raw_with_defaults(
        view: Option<&str>,
        filter: Option<&str>,
        sort: Option<&str>,
        offset: Option<u32>,
        defaults: UiPreferences,
    ) -> Self {
        Self {
            view: parse_or_default(view, defaults.default_view),
            filter: parse_or_default(filter, defaults.default_filter),
            sort: parse_or_default(sort, defaults.default_sort),
            offset: offset.unwrap_or(0),
        }
    }

    /// Normalizes parsed [`StreamParams`], falling back to `defaults` for omitted fields.
    #[must_use]
    pub fn from_params(params: &StreamParams, defaults: UiPreferences) -> Self {
        Self::from_raw_with_defaults(
            params.view.as_deref(),
            params.filter.as_deref(),
            params.sort.as_deref(),
            params.offset,
            defaults,
        )
    }
}

/// Parses an optional query-string value, falling back to `default` when omitted or invalid.
#[must_use]
pub fn parse_or_default<T: FromStr>(raw: Option<&str>, default: T) -> T {
    // Omitted or unrecognized query parameters gracefully fall back to the active default.
    raw.and_then(|s| s.parse().ok()).unwrap_or(default)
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
    service: &ReaderService,
    page_size: u32,
    scope: StreamScope,
    options: NormalizedStreamOptions,
) -> Result<StreamPageData, WebError> {
    let page_size = page_size.max(1);
    let mut entries = service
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

/// Parses a scope descriptor such as `"all"`, `"filtered"`, `"folder:<uuid>"`, or `"feed:<uuid>"`.
///
/// # Errors
/// Returns [`WebError::BadRequest`] if the scope syntax or embedded UUID is invalid.
pub fn parse_scope_spec(raw: &str) -> Result<StreamScope, WebError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        return Ok(StreamScope::All);
    }
    if trimmed.eq_ignore_ascii_case("filtered") {
        return Ok(StreamScope::Filtered);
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
        "unknown stream scope '{trimmed}'; expected 'all', 'filtered', 'folder:<id>', or 'feed:<id>'"
    )))
}
