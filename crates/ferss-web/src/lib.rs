//! Web server and Google Reader UI for `ferss`.

pub mod auth;
mod error;
mod routes;
mod templates;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::middleware;
use axum::routing::{delete, get, patch, post};
use ferss_core::{ReaderService, Store};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::watch;

pub use auth::{
    AuthConfig, HashPasswordError, ParsePasswordHashError, PasswordHash, RequestAuth,
    hash_password, verify_password,
};
pub use error::{ApiError, PageError, WebError};

/// Configuration controlling web UI session semantics, stream pagination, and optional auth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebConfig {
    /// Inactivity gap after which `last_visit_at` advances for "New since last visit" markers.
    pub session_gap: Duration,
    /// Number of entries returned per stream page.
    pub page_size: u32,
    /// Optional single-user authentication configuration (`None` disables auth for localhost use).
    pub auth: Option<AuthConfig>,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            session_gap: Duration::from_mins(30),
            page_size: 50,
            auth: None,
        }
    }
}

/// Shared application state injected into all Axum handlers.
#[derive(Debug)]
pub struct WebState {
    service: Arc<ReaderService>,
    config: WebConfig,
    sessions: auth::SessionStore,
}

impl WebState {
    /// Constructs a new [`WebState`] from a shared [`ReaderService`] and [`WebConfig`].
    #[must_use]
    pub fn new(service: Arc<ReaderService>, config: WebConfig) -> Self {
        Self {
            service,
            config,
            sessions: auth::SessionStore::new(),
        }
    }

    /// Returns a borrowed handle to the [`ReaderService`].
    #[must_use]
    pub fn service(&self) -> &ReaderService {
        &self.service
    }

    /// Returns the shared `Arc<ReaderService>` needed by concurrent batch refreshes.
    #[must_use]
    pub const fn service_arc(&self) -> &Arc<ReaderService> {
        &self.service
    }

    /// Returns a borrowed handle to the underlying [`Store`].
    #[must_use]
    pub fn store(&self) -> &Store {
        self.service.store()
    }

    /// Returns the active [`WebConfig`].
    #[must_use]
    pub const fn config(&self) -> &WebConfig {
        &self.config
    }

    /// Returns the in-memory session store used when authentication is enabled.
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
    Router::new()
        // Static assets embedded into the binary
        .route("/assets/style.css", get(routes::assets::stylesheet))
        .route("/assets/app.js", get(routes::assets::script))
        .route("/assets/logo.svg", get(routes::assets::logo))
        .route("/assets/favicon.svg", get(routes::assets::favicon))
        // Authentication
        .route("/login", get(routes::auth::login_page))
        .route("/login", post(routes::auth::login_submit))
        .route("/logout", post(routes::auth::logout))
        // HTML pages
        .route("/", get(routes::pages::overview))
        .route("/stream/all", get(routes::pages::stream_all))
        .route("/stream/folder/{id}", get(routes::pages::stream_folder))
        .route("/stream/feed/{id}", get(routes::pages::stream_feed))
        .route("/search", get(routes::pages::search))
        // JSON & fragment API
        .route("/api/discover", post(routes::api::discover))
        .route("/api/feeds", post(routes::api::subscribe_feed))
        .route("/api/feeds/{id}", patch(routes::api::update_feed))
        .route("/api/feeds/{id}", delete(routes::api::delete_feed))
        .route("/api/feeds/{id}/refresh", post(routes::api::refresh_feed))
        .route("/api/refresh", post(routes::api::refresh_all))
        .route("/api/folders", post(routes::api::create_folder))
        .route("/api/folders/reorder", post(routes::api::reorder_folders))
        .route("/api/folders/{id}", patch(routes::api::rename_folder))
        .route("/api/folders/{id}", delete(routes::api::delete_folder))
        .route("/api/entries/read", post(routes::api::set_entries_read))
        .route(
            "/api/entries/{id}/full-text",
            post(routes::api::fetch_full_text),
        )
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

/// Serves `ferss` on `listener` until `shutdown` transitions to `true` (or its sender drops).
///
/// # Errors
/// Returns [`ServeError`] if Axum encounters a listener or server I/O error.
pub async fn serve(
    listener: TcpListener,
    state: Arc<WebState>,
    shutdown: watch::Receiver<bool>,
) -> Result<(), ServeError> {
    let app = router(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(wait_for_shutdown(shutdown))
        .await
        .map_err(ServeError)
}

async fn wait_for_shutdown(mut shutdown: watch::Receiver<bool>) {
    // Ignoring `RecvError`: a dropped sender signals that the server should shut down.
    let _ = shutdown.wait_for(|&stop| stop).await;
}
