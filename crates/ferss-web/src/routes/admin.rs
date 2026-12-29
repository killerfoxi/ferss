//! Admin dashboard HTML pages and JSON management endpoints.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::Html;
use axum::{Extension, Json};
use ferss_core::{FeedId, ReaderService, Username};
use serde::Serialize;

use crate::WebState;
use crate::auth::{AuthMode, RequestAuth};
use crate::error::{ApiError, PageError, WebError};
use crate::templates::admin as admin_tpl;
use crate::templates::layout::{self, ActiveNav, PageContext};
use crate::users::{UserDetail, UserStoreManager, UserSummary};

use super::pages::page_prelude;

/// Response body for `GET /api/admin/users`.
#[derive(Debug, Serialize)]
pub struct AdminUsersResponse {
    /// Summaries of all discovered user stores, sorted by username.
    pub users: Vec<UserSummary>,
}

/// Response body for `DELETE /api/admin/users/{username}/feeds/{feed_id}`.
#[derive(Debug, Serialize)]
pub struct AdminPurgeFeedResponse {
    /// Always `true`.
    pub deleted: bool,
    /// Number of stored entries permanently removed with the feed.
    pub entries_removed: u64,
    /// Updated aggregate summary for the target user.
    pub summary: UserSummary,
}

/// Response body for `DELETE /api/admin/users/{username}/entries`.
#[derive(Debug, Serialize)]
pub struct AdminClearEntriesResponse {
    /// Always `true`.
    pub cleared: bool,
    /// Number of stored entries permanently removed.
    pub entries_removed: u64,
    /// Updated aggregate summary for the target user.
    pub summary: UserSummary,
}

/// Response body for `DELETE /api/admin/users/{username}`.
#[derive(Debug, Serialize)]
pub struct AdminDeleteUserResponse {
    /// Always `true`.
    pub deleted: bool,
    /// Deleted username.
    pub username: Username,
}

/// Renders the admin dashboard summarizing all isolated user stores (`GET /admin`).
///
/// # Errors
/// Returns [`PageError`] if the caller is not an administrator or loading summaries fails.
pub async fn admin_dashboard(
    State(state): State<Arc<WebState>>,
    Extension(service): Extension<Arc<ReaderService>>,
    Extension(auth): Extension<RequestAuth>,
) -> Result<Html<String>, PageError> {
    let (manager, admin_username, configured_admin) = require_admin(&state, &auth)?;
    let (_now, summary, preferences) = page_prelude(&service, state.config().session_gap).await?;
    let users = manager.list_user_summaries(configured_admin).await?;

    let ctx = PageContext {
        title: "Admin",
        active_nav: ActiveNav::Admin,
        summary: &summary,
        preferences,
        search_query: "",
        stream_controls: None,
        csrf_token: auth.csrf_token(),
        current_user: auth.user(),
    };
    let content = admin_tpl::render_dashboard(&users, admin_username);
    Ok(Html(layout::page_shell(&ctx, &content).into_string()))
}

/// Renders the per-user admin detail and feed management page (`GET /admin/users/{username}`).
///
/// # Errors
/// Returns [`PageError`] if the caller is not an administrator, the username is invalid,
/// the target user does not exist, or loading user details fails.
pub async fn admin_user_detail(
    State(state): State<Arc<WebState>>,
    Extension(service): Extension<Arc<ReaderService>>,
    Extension(auth): Extension<RequestAuth>,
    Path(raw_username): Path<String>,
) -> Result<Html<String>, PageError> {
    let (manager, admin_username, configured_admin) = require_admin(&state, &auth)?;
    let target = parse_target_username(&raw_username)?;
    let detail = manager
        .user_detail(&target, configured_admin)
        .await?
        .ok_or_else(|| WebError::not_found(format!("user '{target}' not found")))?;
    let (now, summary, preferences) = page_prelude(&service, state.config().session_gap).await?;

    let title = format!("Admin — {}", detail.summary.username);
    let ctx = PageContext {
        title: &title,
        active_nav: ActiveNav::Admin,
        summary: &summary,
        preferences,
        search_query: "",
        stream_controls: None,
        csrf_token: auth.csrf_token(),
        current_user: auth.user(),
    };
    let content = admin_tpl::render_user_detail(&detail, admin_username, now);
    Ok(Html(layout::page_shell(&ctx, &content).into_string()))
}

/// Lists all discovered users with store counts and disk usage (`GET /api/admin/users`).
///
/// # Errors
/// Returns [`ApiError`] if the caller is not an administrator or loading summaries fails.
pub async fn api_list_users(
    State(state): State<Arc<WebState>>,
    Extension(auth): Extension<RequestAuth>,
) -> Result<Json<AdminUsersResponse>, ApiError> {
    let (manager, _admin_username, configured_admin) = require_admin(&state, &auth)?;
    let users = manager.list_user_summaries(configured_admin).await?;
    Ok(Json(AdminUsersResponse { users }))
}

/// Returns detailed counts and feeds for a single user (`GET /api/admin/users/{username}`).
///
/// # Errors
/// Returns [`ApiError`] if unauthorized, username is invalid, user is missing, or loading fails.
pub async fn api_user_detail(
    State(state): State<Arc<WebState>>,
    Extension(auth): Extension<RequestAuth>,
    Path(raw_username): Path<String>,
) -> Result<Json<UserDetail>, ApiError> {
    let (manager, _admin_username, configured_admin) = require_admin(&state, &auth)?;
    let target = parse_target_username(&raw_username)?;
    let detail = manager
        .user_detail(&target, configured_admin)
        .await?
        .ok_or_else(|| WebError::not_found(format!("user '{target}' not found")))?;
    Ok(Json(detail))
}

/// Permanently deletes a single feed and its entries/search hits for a user
/// (`DELETE /api/admin/users/{username}/feeds/{feed_id}`).
///
/// # Errors
/// Returns [`ApiError`] if unauthorized, inputs are invalid, user/feed is missing, or purge fails.
pub async fn api_purge_user_feed(
    State(state): State<Arc<WebState>>,
    Extension(auth): Extension<RequestAuth>,
    Path((raw_username, raw_feed_id)): Path<(String, String)>,
) -> Result<Json<AdminPurgeFeedResponse>, ApiError> {
    let (manager, _admin_username, configured_admin) = require_admin(&state, &auth)?;
    let target = parse_target_username(&raw_username)?;
    let feed_id: FeedId = raw_feed_id.parse().map_err(WebError::from)?;

    let purged = manager.purge_user_feed(&target, feed_id).await?;
    let summary = manager
        .user_summary(&target, configured_admin)
        .await?
        .ok_or_else(|| WebError::not_found(format!("user '{target}' not found")))?;
    Ok(Json(AdminPurgeFeedResponse {
        deleted: true,
        entries_removed: purged.entries_removed,
        summary,
    }))
}

/// Clears all entries and search hits for a user while preserving subscriptions
/// (`DELETE /api/admin/users/{username}/entries`).
///
/// # Errors
/// Returns [`ApiError`] if unauthorized, username is invalid, user is missing, or clearing fails.
pub async fn api_clear_user_entries(
    State(state): State<Arc<WebState>>,
    Extension(auth): Extension<RequestAuth>,
    Path(raw_username): Path<String>,
) -> Result<Json<AdminClearEntriesResponse>, ApiError> {
    let (manager, _admin_username, configured_admin) = require_admin(&state, &auth)?;
    let target = parse_target_username(&raw_username)?;

    let cleared = manager.clear_user_entries(&target).await?;
    let summary = manager
        .user_summary(&target, configured_admin)
        .await?
        .ok_or_else(|| WebError::not_found(format!("user '{target}' not found")))?;
    Ok(Json(AdminClearEntriesResponse {
        cleared: true,
        entries_removed: cleared.entries_removed,
        summary,
    }))
}

/// Permanently deletes a user's isolated store directory (`DELETE /api/admin/users/{username}`).
///
/// # Errors
/// Returns [`ApiError`] if unauthorized, username is invalid, targeting the active admin user,
/// the target user does not exist, or deleting the directory fails.
pub async fn api_delete_user(
    State(state): State<Arc<WebState>>,
    Extension(auth): Extension<RequestAuth>,
    Path(raw_username): Path<String>,
) -> Result<Json<AdminDeleteUserResponse>, ApiError> {
    let (manager, admin_username, _configured_admin) = require_admin(&state, &auth)?;
    let target = parse_target_username(&raw_username)?;
    if &target == admin_username {
        return Err(WebError::bad_request("cannot delete the active admin user").into());
    }

    let removed = manager.delete_user(&target).await?;
    if !removed {
        return Err(WebError::not_found(format!("user '{target}' not found")).into());
    }
    Ok(Json(AdminDeleteUserResponse {
        deleted: true,
        username: target,
    }))
}

fn require_admin<'a>(
    state: &'a WebState,
    auth: &'a RequestAuth,
) -> Result<
    (
        &'a Arc<UserStoreManager>,
        &'a Username,
        Option<&'a Username>,
    ),
    WebError,
> {
    let Some(admin_user) = auth.user().filter(|user| user.is_admin) else {
        return Err(WebError::forbidden("admin privileges required"));
    };
    let Some(manager) = state.user_manager() else {
        return Err(WebError::forbidden("admin privileges required"));
    };
    let configured_admin = match &state.config().auth {
        AuthMode::TrustedProxy(proxy) => proxy.admin_user.as_ref(),
        AuthMode::None | AuthMode::Password(_) => None,
    };
    Ok((manager, &admin_user.username, configured_admin))
}

fn parse_target_username(raw: &str) -> Result<Username, WebError> {
    Username::parse(raw).map_err(|err| WebError::bad_request(err.to_string()))
}
