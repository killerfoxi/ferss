//! Server-rendered HTML page handlers for Home Overview, Streams, and Search.

use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::extract::{Path, Query, State};
use axum::response::Html;
use ferss_core::{
    EmptySearchQueryError, FeedId, FolderId, ReadFilter, ReaderService, SearchQuery,
    SidebarSummary, StreamScope, UiPreferences, UnixMillis,
};
use serde::Deserialize;

use crate::WebState;
use crate::auth::RequestAuth;
use crate::error::{PageError, WebError};
use crate::templates::layout::{self, ActiveNav, PageContext, StreamControls};
use crate::templates::{overview, scope_spec, search as search_tpl, stream};

use super::{
    NormalizedStreamOptions, StreamParams, load_stream_page, parse_or_default, parse_scope_spec,
};

const SEARCH_LIMIT: u32 = 50;

/// Renders the Home / Overview page (`GET /`).
///
/// # Errors
/// Returns [`PageError`] if updating the session watermark or loading overview counts fails.
pub async fn overview(
    State(state): State<Arc<WebState>>,
    Extension(service): Extension<Arc<ReaderService>>,
    Extension(auth): Extension<RequestAuth>,
) -> Result<Html<String>, PageError> {
    let (now, summary, preferences) = page_prelude(&service, state.config().session_gap).await?;
    let ctx = PageContext {
        title: "Home",
        active_nav: ActiveNav::Overview,
        summary: &summary,
        preferences,
        search_query: "",
        stream_controls: None,
        csrf_token: auth.csrf_token(),
        current_user: auth.user(),
    };
    let content = overview::render(&summary, now);
    Ok(Html(layout::page_shell(&ctx, &content).into_string()))
}

/// Renders the All Items stream page (`GET /stream/all`).
///
/// # Errors
/// Returns [`PageError`] if updating session state or querying entries fails.
pub async fn stream_all(
    State(state): State<Arc<WebState>>,
    Extension(service): Extension<Arc<ReaderService>>,
    Extension(auth): Extension<RequestAuth>,
    Query(params): Query<StreamParams>,
) -> Result<Html<String>, PageError> {
    let (now, summary, preferences) = page_prelude(&service, state.config().session_gap).await?;
    let options = NormalizedStreamOptions::from_params(&params, preferences);
    let scope = StreamScope::All;
    let page = load_stream_page(&service, state.config().page_size, scope, options).await?;

    let ctx = PageContext {
        title: "All Items",
        active_nav: ActiveNav::AllItems,
        summary: &summary,
        preferences,
        search_query: "",
        stream_controls: Some(StreamControls {
            scope,
            view: options.view,
            filter: options.filter,
            sort: options.sort,
            refresh_feed_id: None,
        }),
        csrf_token: auth.csrf_token(),
        current_user: auth.user(),
    };
    let content = stream::render(&stream::StreamPage {
        header: stream::StreamHeader::All {
            total_unread: summary.total_unread,
        },
        entries: &page.entries,
        view: options.view,
        filter: options.filter,
        sort: options.sort,
        snapshot_at: now,
        has_more: page.has_more,
        next_offset: page.next_offset,
    });
    Ok(Html(layout::page_shell(&ctx, &content).into_string()))
}

/// Renders a single folder stream page (`GET /stream/folder/{id}`).
///
/// # Errors
/// Returns [`PageError`] if `id` is invalid, the folder is missing, or querying fails.
pub async fn stream_folder(
    State(state): State<Arc<WebState>>,
    Extension(service): Extension<Arc<ReaderService>>,
    Extension(auth): Extension<RequestAuth>,
    Path(raw_id): Path<String>,
    Query(params): Query<StreamParams>,
) -> Result<Html<String>, PageError> {
    let folder_id: FolderId = raw_id.parse().map_err(WebError::from)?;
    let (now, summary, preferences) = page_prelude(&service, state.config().session_gap).await?;
    let options = NormalizedStreamOptions::from_params(&params, preferences);
    let folder_overview = summary
        .folders
        .iter()
        .find(|f| f.folder.id == folder_id)
        .ok_or_else(|| WebError::not_found(format!("folder {folder_id} not found")))?;

    let scope = StreamScope::Folder(folder_id);
    let page = load_stream_page(&service, state.config().page_size, scope, options).await?;

    let ctx = PageContext {
        title: folder_overview.folder.name.as_str(),
        active_nav: ActiveNav::Folder(folder_id),
        summary: &summary,
        preferences,
        search_query: "",
        stream_controls: Some(StreamControls {
            scope,
            view: options.view,
            filter: options.filter,
            sort: options.sort,
            refresh_feed_id: None,
        }),
        csrf_token: auth.csrf_token(),
        current_user: auth.user(),
    };
    let content = stream::render(&stream::StreamPage {
        header: stream::StreamHeader::Folder {
            folder: &folder_overview.folder,
            unread_count: folder_overview.unread_count,
        },
        entries: &page.entries,
        view: options.view,
        filter: options.filter,
        sort: options.sort,
        snapshot_at: now,
        has_more: page.has_more,
        next_offset: page.next_offset,
    });
    Ok(Html(layout::page_shell(&ctx, &content).into_string()))
}

/// Renders a single feed stream page (`GET /stream/feed/{id}`).
///
/// # Errors
/// Returns [`PageError`] if `id` is invalid, the feed is missing, or querying fails.
pub async fn stream_feed(
    State(state): State<Arc<WebState>>,
    Extension(service): Extension<Arc<ReaderService>>,
    Extension(auth): Extension<RequestAuth>,
    Path(raw_id): Path<String>,
    Query(params): Query<StreamParams>,
) -> Result<Html<String>, PageError> {
    let feed_id: FeedId = raw_id.parse().map_err(WebError::from)?;
    let (now, summary, preferences) = page_prelude(&service, state.config().session_gap).await?;
    let options = NormalizedStreamOptions::from_params(&params, preferences);
    let feed_overview = summary
        .folders
        .iter()
        .flat_map(|folder| folder.feeds.iter())
        .chain(summary.uncategorized.iter())
        .find(|f| f.feed.id == feed_id)
        .ok_or_else(|| WebError::not_found(format!("feed {feed_id} not found")))?;

    let scope = StreamScope::Feed(feed_id);
    let page = load_stream_page(&service, state.config().page_size, scope, options).await?;

    let ctx = PageContext {
        title: feed_overview.feed.display_title(),
        active_nav: ActiveNav::Feed(feed_id),
        summary: &summary,
        preferences,
        search_query: "",
        stream_controls: Some(StreamControls {
            scope,
            view: options.view,
            filter: options.filter,
            sort: options.sort,
            refresh_feed_id: Some(feed_id),
        }),
        csrf_token: auth.csrf_token(),
        current_user: auth.user(),
    };
    let content = stream::render(&stream::StreamPage {
        header: stream::StreamHeader::Feed {
            feed: &feed_overview.feed,
            unread_count: feed_overview.unread_count,
            summary: &summary,
        },
        entries: &page.entries,
        view: options.view,
        filter: options.filter,
        sort: options.sort,
        snapshot_at: now,
        has_more: page.has_more,
        next_offset: page.next_offset,
    });
    Ok(Html(layout::page_shell(&ctx, &content).into_string()))
}

/// Query parameters for the full-text search page (`GET /search`).
#[derive(Debug, Default, Deserialize)]
pub struct SearchParams {
    /// Free-text search query.
    pub q: Option<String>,
    /// Optional scope (`"all"`, `"folder:<id>"`, or `"feed:<id>"`).
    pub scope: Option<String>,
    /// Optional read filter (`"all"` default or `"unread"`).
    pub filter: Option<String>,
}

/// Renders the Tantivy BM25 search results page (`GET /search`).
///
/// # Errors
/// Returns [`PageError`] if the scope is malformed or database/search execution fails.
pub async fn search(
    State(state): State<Arc<WebState>>,
    Extension(service): Extension<Arc<ReaderService>>,
    Extension(auth): Extension<RequestAuth>,
    Query(params): Query<SearchParams>,
) -> Result<Html<String>, PageError> {
    let (now, summary, preferences) = page_prelude(&service, state.config().session_gap).await?;

    let raw_query = params.q.unwrap_or_default();
    let scope = params
        .scope
        .as_deref()
        .map_or(Ok(StreamScope::All), parse_scope_spec)?;
    let filter = parse_or_default(params.filter.as_deref(), ReadFilter::All);
    let hits = match SearchQuery::parse(&raw_query) {
        Ok(parsed) => {
            service
                .store()
                .search_entries(&parsed, scope, filter, SEARCH_LIMIT)
                .await?
        }
        Err(EmptySearchQueryError) => Vec::new(),
    };

    let scope_token = scope_spec(scope);
    let ctx = PageContext {
        title: "Search",
        active_nav: ActiveNav::Search,
        summary: &summary,
        preferences,
        search_query: raw_query.trim(),
        stream_controls: None,
        csrf_token: auth.csrf_token(),
        current_user: auth.user(),
    };
    let content = search_tpl::render(&search_tpl::SearchPage {
        query: &raw_query,
        scope_spec: &scope_token,
        filter,
        summary: &summary,
        hits: &hits,
        now,
    });
    Ok(Html(layout::page_shell(&ctx, &content).into_string()))
}

pub(super) async fn page_prelude(
    service: &ReaderService,
    session_gap: Duration,
) -> Result<(UnixMillis, SidebarSummary, UiPreferences), WebError> {
    let now = UnixMillis::now();
    service.store().touch_session(now, session_gap).await?;
    let summary = service.store().sidebar_summary().await?;
    let preferences = service.store().ui_preferences().await?;
    Ok((now, summary, preferences))
}
