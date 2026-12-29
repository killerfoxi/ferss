//! Per-user isolated store registry and multi-user background polling coordinator.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ferss_core::db::OpenStoreError;
use ferss_core::{
    BuildHttpClientError, FeedHttpClient, FeedHttpClientConfig, PollerConfig, ReaderService,
    RetentionPolicy, Store, UnixMillis, Username,
};
use thiserror::Error;
use tokio::sync::{Mutex, RwLock, watch};
use tokio::task::JoinHandle;
use tokio::time::{self, MissedTickBehavior};

const POLL_TICK_CAP: Duration = Duration::from_secs(60);

/// Error returned when opening or initializing an isolated per-user [`ReaderService`].
#[derive(Debug, Error)]
pub enum OpenUserStoreError {
    /// Opening the local Turso database or Tantivy search index failed.
    #[error("failed to open store for user '{username}'")]
    OpenStore {
        /// Normalized username whose store failed to open.
        username: Username,
        /// Underlying store initialization error.
        #[source]
        source: OpenStoreError,
    },
}

/// Error returned when enumerating user store directories from disk.
#[derive(Debug, Error)]
#[error("failed to read users directory {}", path.display())]
pub struct ListUsersError {
    /// Root directory scanned for per-user stores.
    pub path: PathBuf,
    /// Underlying I/O error.
    #[source]
    pub source: std::io::Error,
}

/// Thread-safe registry lazily opening one isolated [`Store`] and [`ReaderService`] per user.
#[derive(Debug)]
pub struct UserStoreManager {
    users_root: PathBuf,
    poller_config: PollerConfig,
    retention_policy: RetentionPolicy,
    http_client: FeedHttpClient,
    stores: RwLock<BTreeMap<Username, Arc<ReaderService>>>,
    open_lock: Mutex<()>,
}

impl UserStoreManager {
    /// Creates a new [`UserStoreManager`] storing each user's database and FTS index under
    /// `users_root/<username>/`.
    ///
    /// # Errors
    /// Returns [`BuildHttpClientError`] if the shared outbound HTTP client cannot be built.
    pub fn new(
        users_root: PathBuf,
        poller_config: PollerConfig,
        retention_policy: RetentionPolicy,
    ) -> Result<Self, BuildHttpClientError> {
        let http_client = FeedHttpClient::new(FeedHttpClientConfig {
            timeout: poller_config.request_timeout,
            max_body_bytes: poller_config.max_body_bytes,
            ..FeedHttpClientConfig::default()
        })?;
        Ok(Self {
            users_root,
            poller_config,
            retention_policy,
            http_client,
            stores: RwLock::new(BTreeMap::new()),
            open_lock: Mutex::new(()),
        })
    }

    /// Returns the root directory containing isolated per-user stores.
    #[must_use]
    pub fn users_root(&self) -> &Path {
        &self.users_root
    }

    /// Returns the cached [`ReaderService`] for `username`, opening it lazily on first access.
    ///
    /// Uses a double-checked lock so concurrent first requests for the same user open the
    /// database only once.
    ///
    /// # Errors
    /// Returns [`OpenUserStoreError`] if creating or opening the user's local store fails.
    pub async fn service_for_user(
        &self,
        username: &Username,
    ) -> Result<Arc<ReaderService>, OpenUserStoreError> {
        if let Some(existing) = self.stores.read().await.get(username) {
            return Ok(Arc::clone(existing));
        }

        let _open_guard = self.open_lock.lock().await;
        if let Some(existing) = self.stores.read().await.get(username) {
            return Ok(Arc::clone(existing));
        }

        let user_dir = self.users_root.join(username.as_str());
        let store = Arc::new(Store::open_local(&user_dir).await.map_err(|source| {
            OpenUserStoreError::OpenStore {
                username: username.clone(),
                source,
            }
        })?);
        let service = Arc::new(ReaderService::new(
            store,
            self.http_client.clone(),
            self.poller_config,
            self.retention_policy,
        ));
        self.stores
            .write()
            .await
            .insert(username.clone(), Arc::clone(&service));
        Ok(service)
    }

    /// Returns all known usernames sorted alphabetically, combining valid directory entries under
    /// `users_root` with already-loaded stores.
    ///
    /// # Errors
    /// Returns [`ListUsersError`] if `users_root` exists but cannot be read.
    pub async fn discover_usernames(&self) -> Result<Vec<Username>, ListUsersError> {
        let mut users: BTreeSet<Username> = self.stores.read().await.keys().cloned().collect();

        match std::fs::read_dir(&self.users_root) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    // Ignore unreadable entries, non-directories, or unnormalized/invalid usernames.
                    if entry.file_type().is_ok_and(|ft| ft.is_dir())
                        && let Some(raw_name) = entry.file_name().to_str()
                        && let Ok(username) = Username::parse(raw_name)
                        && username.as_str() == raw_name
                    {
                        users.insert(username);
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(ListUsersError {
                    path: self.users_root.clone(),
                    source,
                });
            }
        }

        Ok(users.into_iter().collect())
    }

    /// Spawns background polling and retention-pruning tasks across all discovered users.
    ///
    /// Exits cleanly when `shutdown` transitions to `true` or its sender drops.
    #[must_use]
    pub fn spawn_background_tasks(
        self: &Arc<Self>,
        mut shutdown: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        let manager = Arc::clone(self);
        let poll_tick_duration = manager
            .poller_config
            .default_interval
            .min(POLL_TICK_CAP)
            .max(Duration::from_millis(50));
        let prune_duration = manager
            .poller_config
            .prune_interval
            .max(Duration::from_millis(50));

        tokio::spawn(async move {
            let mut poll_ticker = time::interval(poll_tick_duration);
            poll_ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let mut prune_ticker = time::interval(prune_duration);
            prune_ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

            // Consume the immediate initial tick so server startup finishes before polling.
            poll_ticker.tick().await;
            prune_ticker.tick().await;

            loop {
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            break;
                        }
                    }
                    _ = poll_ticker.tick() => {
                        manager.poll_all_users().await;
                    }
                    _ = prune_ticker.tick() => {
                        manager.prune_all_users().await;
                    }
                }
            }
        })
    }

    async fn poll_all_users(&self) {
        let usernames = match self.discover_usernames().await {
            Ok(users) => users,
            Err(err) => {
                tracing::warn!(error = %err, "failed to discover users for background polling");
                return;
            }
        };
        let now = UnixMillis::now();
        for username in usernames {
            let service = match self.service_for_user(&username).await {
                Ok(svc) => svc,
                Err(err) => {
                    tracing::warn!(user = %username, error = %err, "failed to open user store for polling");
                    continue;
                }
            };
            if let Err(err) = service.poll_due_feeds(now).await {
                tracing::warn!(user = %username, error = %err, "background feed poll failed");
            }
        }
    }

    async fn prune_all_users(&self) {
        let usernames = match self.discover_usernames().await {
            Ok(users) => users,
            Err(err) => {
                tracing::warn!(error = %err, "failed to discover users for retention pruning");
                return;
            }
        };
        let now = UnixMillis::now();
        for username in usernames {
            let service = match self.service_for_user(&username).await {
                Ok(svc) => svc,
                Err(err) => {
                    tracing::warn!(user = %username, error = %err, "failed to open user store for pruning");
                    continue;
                }
            };
            if let Err(err) = service.prune_now(now).await {
                tracing::warn!(user = %username, error = %err, "background retention prune failed");
            }
        }
    }
}
