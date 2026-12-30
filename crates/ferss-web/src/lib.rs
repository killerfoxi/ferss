//! Web server and Google Reader UI for `ferss`.

pub mod auth;
mod error;
mod routes;
mod templates;
pub mod users;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::middleware;
use axum::routing::{delete, get, patch, post};
use ferss_core::{ReaderService, Username};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::watch;

pub use auth::{
    AuthConfig, AuthMode, AuthenticatedUser, DEFAULT_PROXY_USER_HEADER, HashPasswordError, IpCidr,
    PROXY_SECRET_HEADER_NAME, ParseIpCidrError, ParsePasswordHashError, ParseProxySecretError,
    ParseProxyUserHeaderError, PasswordHash, ProxyAuthConfig, ProxySecret, RequestAuth,
    hash_password, parse_proxy_user_header, verify_password,
};
pub use error::{ApiError, PageError, WebError};
pub use users::{
    AdminClearEntriesError, AdminPurgeFeedError, AdminUsersError, DeleteUserError, ListUsersError,
    OpenUserStoreError, UserDetail, UserStoreManager, UserSummary,
};

/// Configuration controlling web UI session semantics, stream pagination, and authentication mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebConfig {
    /// Inactivity gap after which `last_visit_at` advances for "New since last visit" markers.
    pub session_gap: Duration,
    /// Number of entries returned per stream page.
    pub page_size: u32,
    /// Active authentication mode (`None`, single-user `Password`, or `TrustedProxy`).
    pub auth: AuthMode,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            session_gap: Duration::from_mins(30),
            page_size: 50,
            auth: AuthMode::None,
        }
    }
}

#[derive(Debug)]
enum ServiceRegistry {
    Single(Arc<ReaderService>),
    MultiUser(Arc<UserStoreManager>),
}

/// Shared application state injected into all Axum handlers.
#[derive(Debug)]
pub struct WebState {
    registry: ServiceRegistry,
    config: WebConfig,
    sessions: auth::SessionStore,
}

impl WebState {
    /// Constructs a new single-store [`WebState`] from a shared [`ReaderService`] and [`WebConfig`].
    #[must_use]
    pub fn new(service: Arc<ReaderService>, config: WebConfig) -> Self {
        Self {
            registry: ServiceRegistry::Single(service),
            config,
            sessions: auth::SessionStore::new(),
        }
    }

    /// Constructs a multi-user [`WebState`] backed by a [`UserStoreManager`].
    #[must_use]
    pub fn new_multi_user(manager: Arc<UserStoreManager>, config: WebConfig) -> Self {
        Self {
            registry: ServiceRegistry::MultiUser(manager),
            config,
            sessions: auth::SessionStore::new(),
        }
    }

    /// Returns the single-user [`ReaderService`] handle when operating in single-store mode.
    #[must_use]
    pub const fn single_service(&self) -> Option<&Arc<ReaderService>> {
        match &self.registry {
            ServiceRegistry::Single(service) => Some(service),
            ServiceRegistry::MultiUser(_) => None,
        }
    }

    /// Returns the [`UserStoreManager`] when operating in multi-user proxy mode.
    #[must_use]
    pub const fn user_manager(&self) -> Option<&Arc<UserStoreManager>> {
        match &self.registry {
            ServiceRegistry::Single(_) => None,
            ServiceRegistry::MultiUser(manager) => Some(manager),
        }
    }

    /// Resolves the [`ReaderService`] for `username`.
    ///
    /// In single-store mode this returns the shared service; in multi-user mode it lazily opens
    /// the user's isolated store.
    ///
    /// # Errors
    /// Returns [`OpenUserStoreError`] if opening the user's local store fails.
    pub async fn service_for_user(
        &self,
        username: &Username,
    ) -> Result<Arc<ReaderService>, OpenUserStoreError> {
        match &self.registry {
            ServiceRegistry::Single(service) => Ok(Arc::clone(service)),
            ServiceRegistry::MultiUser(manager) => manager.service_for_user(username).await,
        }
    }

    /// Returns the active [`WebConfig`].
    #[must_use]
    pub const fn config(&self) -> &WebConfig {
        &self.config
    }

    /// Returns the in-memory session store used when password authentication is enabled.
    #[must_use]
    pub const fn sessions(&self) -> &auth::SessionStore {
        &self.sessions
    }
}

/// Error returned when the Axum HTTP server exits unexpectedly.
#[derive(Debug, Error)]
#[error("HTTP server error")]
pub struct ServeError(#[from] std::io::Error);

/// Builds the complete `ferss` Axum [`Router`] with HTML pages, JSON API, and embedded assets.
pub fn router(state: Arc<WebState>) -> Router {
    asset_routes()
        // Authentication
        .route("/login", get(routes::auth::login_page))
        .route("/login", post(routes::auth::login_submit))
        .route("/logout", post(routes::auth::logout))
        // HTML pages
        .route("/", get(routes::pages::overview))
        .route("/stream/all", get(routes::pages::stream_all))
        .route("/stream/filtered", get(routes::triage::stream_filtered))
        .route("/stream/folder/{id}", get(routes::pages::stream_folder))
        .route("/stream/feed/{id}", get(routes::pages::stream_feed))
        .route("/filters", get(routes::triage::filters_page))
        .route("/search", get(routes::pages::search))
        // Admin dashboard & management API
        .route("/admin", get(routes::admin::admin_dashboard))
        .route(
            "/admin/users/{username}",
            get(routes::admin::admin_user_detail),
        )
        .route("/api/admin/users", get(routes::admin::api_list_users))
        .route(
            "/api/admin/users/{username}",
            get(routes::admin::api_user_detail).delete(routes::admin::api_delete_user),
        )
        .route(
            "/api/admin/users/{username}/feeds/{feed_id}",
            delete(routes::admin::api_purge_user_feed),
        )
        .route(
            "/api/admin/users/{username}/entries",
            delete(routes::admin::api_clear_user_entries),
        )
        // JSON & fragment API
        .route("/api/discover", post(routes::api::discover))
        .route("/api/feeds", post(routes::api::subscribe_feed))
        .route(
            "/api/feeds/subscribe",
            post(routes::api::start_subscribe_job),
        )
        .route(
            "/api/feeds/subscribe/{id}",
            get(routes::api::subscribe_job_status),
        )
        .route("/api/feeds/{id}", patch(routes::api::update_feed))
        .route("/api/feeds/{id}", delete(routes::api::delete_feed))
        .route("/api/feeds/{id}/refresh", post(routes::api::refresh_feed))
        .route("/api/refresh", post(routes::api::refresh_all))
        .route("/api/refresh/status", get(routes::api::refresh_status))
        .route("/api/folders", post(routes::api::create_folder))
        .route("/api/folders/reorder", post(routes::api::reorder_folders))
        .route("/api/folders/{id}", patch(routes::api::rename_folder))
        .route("/api/folders/{id}", delete(routes::api::delete_folder))
        .route("/api/entries/read", post(routes::api::set_entries_read))
        .route(
            "/api/entries/{id}/full-text",
            post(routes::api::fetch_full_text),
        )
        .route(
            "/api/entries/{id}/unmute",
            post(routes::triage::api_unmute_entry),
        )
        .route(
            "/api/triage/rules",
            get(routes::triage::api_list_rules).post(routes::triage::api_create_rule),
        )
        .route(
            "/api/triage/rules/{id}",
            patch(routes::triage::api_update_rule).delete(routes::triage::api_delete_rule),
        )
        .route("/api/triage/reapply", post(routes::triage::api_reapply))
        .route("/api/stream/entries", get(routes::api::stream_entries))
        .route(
            "/api/stream/mark-all-read",
            post(routes::api::mark_all_read),
        )
        .route("/api/session/clear-new", post(routes::api::clear_new))
        .route(
            "/api/settings",
            get(routes::api::settings).post(routes::api::update_settings),
        )
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            auth::require_auth,
        ))
        .with_state(state)
}

fn asset_routes() -> Router<Arc<WebState>> {
    Router::new()
        .route("/assets/style.css", get(routes::assets::stylesheet))
        .route("/assets/app.js", get(routes::assets::script))
        .route("/assets/logo.svg", get(routes::assets::logo))
        .route("/assets/favicon.svg", get(routes::assets::favicon))
        .route(
            "/assets/fonts/ibm-plex-sans-latin.woff2",
            get(routes::assets::font_ibm_plex_sans),
        )
        .route(
            "/assets/fonts/literata-latin.woff2",
            get(routes::assets::font_literata),
        )
        .route(
            "/assets/fonts/ibm-plex-mono-latin-400.woff2",
            get(routes::assets::font_ibm_plex_mono_400),
        )
        .route(
            "/assets/fonts/ibm-plex-mono-latin-600.woff2",
            get(routes::assets::font_ibm_plex_mono_600),
        )
}

/// Serves `ferss` on `listener` until `shutdown` transitions to `true` (or its sender drops).
///
/// # Errors
/// Returns [`ServeError`] if Axum encounters a listener or server I/O error.
pub async fn serve(
    listener: TcpListener,
    state: Arc<WebState>,
    shutdown: watch::Receiver<bool>,
) -> Result<(), ServeError> {
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, app)
        .with_graceful_shutdown(wait_for_shutdown(shutdown))
        .await
        .map_err(ServeError)
}

async fn wait_for_shutdown(mut shutdown: watch::Receiver<bool>) {
    // Ignoring `RecvError`: a dropped sender signals that the server should shut down.
    let _ = shutdown.wait_for(|&stop| stop).await;
}
