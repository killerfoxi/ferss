//! Typed HTTP error mapping for HTML pages and JSON API endpoints.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use ferss_core::db::{
    ClearNewMarkersError, CreateFolderError, CreateTriageRuleError, DeleteFolderError,
    DeleteTriageRuleError, ListFeedsError, ListFoldersError, ListTriageRulesError,
    MarkAllReadError, PreferencesError, PurgeFeedError, QueryStreamError, RenameFolderError,
    ReorderFoldersError, SearchEntriesError, SessionError, SetEntriesReadError,
    SidebarSummaryError, SubscribeFeedError, UnmuteEntryError, UnsubscribeFeedError,
    UpdateFeedError, UpdateTriageRuleError,
};
use ferss_core::{
    ConfidenceOutOfRangeError, DiscoverFeedsError, FetchFullTextError, ParseFeedTitleError,
    ParseFolderNameError, ParseFullTextModeError, ParseIdError, ParseMatchFieldError,
    ParseRegexPatternError, ParseRulePatternError, ParseTriageActionError, ParseUrlError,
    ReapplyTriageError, RefreshAllError, RefreshFeedError, SubscribeError,
};
use serde::Serialize;
use thiserror::Error;

use crate::templates::layout;
use crate::users::{
    AdminClearEntriesError, AdminPurgeFeedError, AdminUsersError, DeleteUserError, ListUsersError,
};

/// Domain-classified error mapped cleanly to an HTTP status code.
#[derive(Debug, Error)]
pub enum WebError {
    /// Malformed client input (`400 Bad Request`).
    #[error("{message}")]
    BadRequest {
        /// Human-readable validation message.
        message: String,
    },
    /// Authenticated caller lacks required permissions (`403 Forbidden`).
    #[error("{message}")]
    Forbidden {
        /// Human-readable authorization message.
        message: String,
    },
    /// Requested resource does not exist (`404 Not Found`).
    #[error("{message}")]
    NotFound {
        /// Human-readable missing-resource message.
        message: String,
    },
    /// Operation conflicts with existing state (`409 Conflict`).
    #[error("{message}")]
    Conflict {
        /// Human-readable conflict message.
        message: String,
    },
    /// Upstream feed or article fetch/parse failed (`502 Bad Gateway`).
    #[error("{message}")]
    BadGateway {
        /// Human-readable upstream error message.
        message: String,
    },
    /// Unexpected internal storage or runtime error (`500 Internal Server Error`).
    #[error("{message}")]
    Internal {
        /// Human-readable error message.
        message: String,
    },
}

impl WebError {
    /// Creates a `400 Bad Request` error.
    #[must_use]
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::BadRequest {
            message: message.into(),
        }
    }

    /// Creates a `403 Forbidden` error.
    #[must_use]
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::Forbidden {
            message: message.into(),
        }
    }

    /// Creates a `404 Not Found` error.
    #[must_use]
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound {
            message: message.into(),
        }
    }

    /// Creates a `409 Conflict` error.
    #[must_use]
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict {
            message: message.into(),
        }
    }

    /// Creates a `502 Bad Gateway` error.
    #[must_use]
    pub fn bad_gateway(message: impl Into<String>) -> Self {
        Self::BadGateway {
            message: message.into(),
        }
    }

    /// Creates a `500 Internal Server Error` error.
    #[must_use]
    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal {
            message: message.into(),
        }
    }

    /// Returns the corresponding HTTP status code.
    #[must_use]
    pub const fn status_code(&self) -> StatusCode {
        match self {
            Self::BadRequest { .. } => StatusCode::BAD_REQUEST,
            Self::Forbidden { .. } => StatusCode::FORBIDDEN,
            Self::NotFound { .. } => StatusCode::NOT_FOUND,
            Self::Conflict { .. } => StatusCode::CONFLICT,
            Self::BadGateway { .. } => StatusCode::BAD_GATEWAY,
            Self::Internal { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// Returns the short HTTP status heading.
    #[must_use]
    pub const fn title(&self) -> &'static str {
        match self {
            Self::BadRequest { .. } => "Bad Request",
            Self::Forbidden { .. } => "Forbidden",
            Self::NotFound { .. } => "Not Found",
            Self::Conflict { .. } => "Conflict",
            Self::BadGateway { .. } => "Upstream Error",
            Self::Internal { .. } => "Internal Server Error",
        }
    }
}

/// Wrapper returning [`WebError`] as a JSON payload (`{ "error": "..." }`).
#[derive(Debug)]
pub struct ApiError(pub WebError);

#[derive(Debug, Serialize)]
struct ErrorPayload<'a> {
    error: &'a str,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.0.status_code();
        let message = self.0.to_string();
        if status.is_server_error() {
            tracing::error!(status = %status, error = %message, "API request failed");
        }
        (status, Json(ErrorPayload { error: &message })).into_response()
    }
}

impl<E: Into<WebError>> From<E> for ApiError {
    fn from(err: E) -> Self {
        Self(err.into())
    }
}

/// Wrapper returning [`WebError`] as a styled HTML error page.
#[derive(Debug)]
pub struct PageError(pub WebError);

impl IntoResponse for PageError {
    fn into_response(self) -> Response {
        let status = self.0.status_code();
        let message = self.0.to_string();
        if status.is_server_error() {
            tracing::error!(status = %status, error = %message, "page request failed");
        }
        let html = layout::error_page(status.as_u16(), self.0.title(), &message);
        (status, Html(html.into_string())).into_response()
    }
}

impl<E: Into<WebError>> From<E> for PageError {
    fn from(err: E) -> Self {
        Self(err.into())
    }
}

impl From<ParseIdError> for WebError {
    fn from(err: ParseIdError) -> Self {
        Self::bad_request(err.to_string())
    }
}

impl From<ParseUrlError> for WebError {
    fn from(err: ParseUrlError) -> Self {
        Self::bad_request(err.to_string())
    }
}

impl From<ParseFolderNameError> for WebError {
    fn from(err: ParseFolderNameError) -> Self {
        Self::bad_request(err.to_string())
    }
}

impl From<ParseFeedTitleError> for WebError {
    fn from(err: ParseFeedTitleError) -> Self {
        Self::bad_request(err.to_string())
    }
}

impl From<ParseFullTextModeError> for WebError {
    fn from(err: ParseFullTextModeError) -> Self {
        Self::bad_request(err.to_string())
    }
}

impl From<DiscoverFeedsError> for WebError {
    fn from(err: DiscoverFeedsError) -> Self {
        match err {
            DiscoverFeedsError::InvalidUrl(e) => Self::bad_request(e.to_string()),
            DiscoverFeedsError::NoFeedsFound { .. } => Self::not_found(err.to_string()),
            DiscoverFeedsError::Fetch(_) => Self::bad_gateway(err.to_string()),
        }
    }
}

impl From<SubscribeFeedError> for WebError {
    fn from(err: SubscribeFeedError) -> Self {
        match err {
            SubscribeFeedError::AlreadySubscribed { .. } => Self::conflict(err.to_string()),
            SubscribeFeedError::FolderNotFound { .. } => Self::not_found(err.to_string()),
            SubscribeFeedError::Database(_)
            | SubscribeFeedError::Decode(_)
            | SubscribeFeedError::SyncEvent(_) => Self::internal(err.to_string()),
        }
    }
}

impl From<SubscribeError> for WebError {
    fn from(err: SubscribeError) -> Self {
        match err {
            SubscribeError::Store(e) => e.into(),
            SubscribeError::CustomTitle(e) => e.into(),
            SubscribeError::Refresh(e) => e.into(),
        }
    }
}

impl From<UpdateFeedError> for WebError {
    fn from(err: UpdateFeedError) -> Self {
        match err {
            UpdateFeedError::NotFound { .. } | UpdateFeedError::FolderNotFound { .. } => {
                Self::not_found(err.to_string())
            }
            UpdateFeedError::Database(_)
            | UpdateFeedError::Decode(_)
            | UpdateFeedError::SyncEvent(_) => Self::internal(err.to_string()),
        }
    }
}

impl From<UnsubscribeFeedError> for WebError {
    fn from(err: UnsubscribeFeedError) -> Self {
        match err {
            UnsubscribeFeedError::NotFound { .. } => Self::not_found(err.to_string()),
            UnsubscribeFeedError::Database(_)
            | UnsubscribeFeedError::Decode(_)
            | UnsubscribeFeedError::SyncEvent(_) => Self::internal(err.to_string()),
        }
    }
}

impl From<RefreshFeedError> for WebError {
    fn from(err: RefreshFeedError) -> Self {
        match err {
            RefreshFeedError::NotFound { .. } => Self::not_found(err.to_string()),
            RefreshFeedError::LoadFeed(_)
            | RefreshFeedError::FilterSeen(_)
            | RefreshFeedError::LoadRules(_)
            | RefreshFeedError::Ingest(_)
            | RefreshFeedError::RecordPoll(_)
            | RefreshFeedError::RedirectUpdate(_)
            | RefreshFeedError::TaskJoin(_) => Self::internal(err.to_string()),
        }
    }
}

impl From<RefreshAllError> for WebError {
    fn from(err: RefreshAllError) -> Self {
        match err {
            RefreshAllError::ListFeeds(_) => Self::internal(err.to_string()),
            RefreshAllError::Refresh(e) => e.into(),
        }
    }
}

impl From<CreateFolderError> for WebError {
    fn from(err: CreateFolderError) -> Self {
        match err {
            CreateFolderError::AlreadyExists { .. } => Self::conflict(err.to_string()),
            CreateFolderError::Database(_)
            | CreateFolderError::Decode(_)
            | CreateFolderError::SyncEvent(_) => Self::internal(err.to_string()),
        }
    }
}

impl From<RenameFolderError> for WebError {
    fn from(err: RenameFolderError) -> Self {
        match err {
            RenameFolderError::NotFound { .. } => Self::not_found(err.to_string()),
            RenameFolderError::AlreadyExists { .. } => Self::conflict(err.to_string()),
            RenameFolderError::Database(_) | RenameFolderError::SyncEvent(_) => {
                Self::internal(err.to_string())
            }
        }
    }
}

impl From<DeleteFolderError> for WebError {
    fn from(err: DeleteFolderError) -> Self {
        match err {
            DeleteFolderError::NotFound { .. } => Self::not_found(err.to_string()),
            DeleteFolderError::Database(_) | DeleteFolderError::SyncEvent(_) => {
                Self::internal(err.to_string())
            }
        }
    }
}

impl From<ReorderFoldersError> for WebError {
    fn from(err: ReorderFoldersError) -> Self {
        match err {
            ReorderFoldersError::DuplicateFolder { .. } => Self::bad_request(err.to_string()),
            ReorderFoldersError::NotFound { .. } => Self::not_found(err.to_string()),
            ReorderFoldersError::Database(_)
            | ReorderFoldersError::Decode(_)
            | ReorderFoldersError::SyncEvent(_) => Self::internal(err.to_string()),
        }
    }
}

impl From<FetchFullTextError> for WebError {
    fn from(err: FetchFullTextError) -> Self {
        match err {
            FetchFullTextError::NotFound { .. } => Self::not_found(err.to_string()),
            FetchFullTextError::MissingUrl { .. } => Self::bad_request(err.to_string()),
            FetchFullTextError::Fetch(_) | FetchFullTextError::Extract(_) => {
                Self::bad_gateway(err.to_string())
            }
            FetchFullTextError::Query(_)
            | FetchFullTextError::Save(_)
            | FetchFullTextError::TaskJoin(_) => Self::internal(err.to_string()),
        }
    }
}

impl From<SessionError> for WebError {
    fn from(err: SessionError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<ClearNewMarkersError> for WebError {
    fn from(err: ClearNewMarkersError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<SidebarSummaryError> for WebError {
    fn from(err: SidebarSummaryError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<QueryStreamError> for WebError {
    fn from(err: QueryStreamError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<ListFeedsError> for WebError {
    fn from(err: ListFeedsError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<ListFoldersError> for WebError {
    fn from(err: ListFoldersError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<SetEntriesReadError> for WebError {
    fn from(err: SetEntriesReadError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<MarkAllReadError> for WebError {
    fn from(err: MarkAllReadError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<PreferencesError> for WebError {
    fn from(err: PreferencesError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<SearchEntriesError> for WebError {
    fn from(err: SearchEntriesError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<ListUsersError> for WebError {
    fn from(err: ListUsersError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<AdminUsersError> for WebError {
    fn from(err: AdminUsersError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<AdminPurgeFeedError> for WebError {
    fn from(err: AdminPurgeFeedError) -> Self {
        match err {
            AdminPurgeFeedError::UserNotFound { .. }
            | AdminPurgeFeedError::Purge(PurgeFeedError::NotFound { .. }) => {
                Self::not_found(err.to_string())
            }
            AdminPurgeFeedError::List(_)
            | AdminPurgeFeedError::OpenStore(_)
            | AdminPurgeFeedError::Purge(_) => Self::internal(err.to_string()),
        }
    }
}

impl From<AdminClearEntriesError> for WebError {
    fn from(err: AdminClearEntriesError) -> Self {
        match err {
            AdminClearEntriesError::UserNotFound { .. } => Self::not_found(err.to_string()),
            AdminClearEntriesError::List(_)
            | AdminClearEntriesError::OpenStore(_)
            | AdminClearEntriesError::Clear(_) => Self::internal(err.to_string()),
        }
    }
}

impl From<DeleteUserError> for WebError {
    fn from(err: DeleteUserError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<ConfidenceOutOfRangeError> for WebError {
    fn from(err: ConfidenceOutOfRangeError) -> Self {
        Self::bad_request(err.to_string())
    }
}

impl From<ParseRulePatternError> for WebError {
    fn from(err: ParseRulePatternError) -> Self {
        Self::bad_request(err.to_string())
    }
}

impl From<ParseRegexPatternError> for WebError {
    fn from(err: ParseRegexPatternError) -> Self {
        Self::bad_request(err.to_string())
    }
}

impl From<ParseTriageActionError> for WebError {
    fn from(err: ParseTriageActionError) -> Self {
        Self::bad_request(err.to_string())
    }
}

impl From<ParseMatchFieldError> for WebError {
    fn from(err: ParseMatchFieldError) -> Self {
        Self::bad_request(err.to_string())
    }
}

impl From<CreateTriageRuleError> for WebError {
    fn from(err: CreateTriageRuleError) -> Self {
        match err {
            CreateTriageRuleError::FeedNotFound { .. } => Self::not_found(err.to_string()),
            CreateTriageRuleError::SerializeMatcher(_)
            | CreateTriageRuleError::Database(_)
            | CreateTriageRuleError::SyncEvent(_) => Self::internal(err.to_string()),
        }
    }
}

impl From<UpdateTriageRuleError> for WebError {
    fn from(err: UpdateTriageRuleError) -> Self {
        match err {
            UpdateTriageRuleError::NotFound { .. } | UpdateTriageRuleError::FeedNotFound { .. } => {
                Self::not_found(err.to_string())
            }
            UpdateTriageRuleError::SerializeMatcher(_)
            | UpdateTriageRuleError::Database(_)
            | UpdateTriageRuleError::Decode(_)
            | UpdateTriageRuleError::SyncEvent(_) => Self::internal(err.to_string()),
        }
    }
}

impl From<DeleteTriageRuleError> for WebError {
    fn from(err: DeleteTriageRuleError) -> Self {
        match err {
            DeleteTriageRuleError::NotFound { .. } => Self::not_found(err.to_string()),
            DeleteTriageRuleError::Database(_) | DeleteTriageRuleError::SyncEvent(_) => {
                Self::internal(err.to_string())
            }
        }
    }
}

impl From<ListTriageRulesError> for WebError {
    fn from(err: ListTriageRulesError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<UnmuteEntryError> for WebError {
    fn from(err: UnmuteEntryError) -> Self {
        match err {
            UnmuteEntryError::NotFound { .. } => Self::not_found(err.to_string()),
            UnmuteEntryError::Database(_)
            | UnmuteEntryError::Decode(_)
            | UnmuteEntryError::SyncEvent(_) => Self::internal(err.to_string()),
        }
    }
}

impl From<ReapplyTriageError> for WebError {
    fn from(err: ReapplyTriageError) -> Self {
        Self::internal(err.to_string())
    }
}
