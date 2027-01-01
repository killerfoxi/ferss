//! Per-user isolated store registry and multi-user background polling coordinator.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ferss_core::db::{
    ClearEntriesError, OpenStoreError, PurgeFeedError, SidebarSummaryError, StoreStatsError,
};
use ferss_core::{
    BuildHttpClientError, ClearEntriesStats, FeedHttpClient, FeedHttpClientConfig, FeedId,
    PollerConfig, PurgeFeedStats, ReaderService, RetentionPolicy, SharedFetchCache, SidebarSummary,
    Store, StoreStats, TriageEngine, UnixMillis, Username,
};
use serde::Serialize;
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

/// Error returned when loading admin summaries or per-user details.
#[derive(Debug, Error)]
pub enum AdminUsersError {
    /// Failed to enumerate user directories.
    #[error(transparent)]
    List(#[from] ListUsersError),
    /// Failed to open a user's store.
    #[error(transparent)]
    OpenStore(#[from] OpenUserStoreError),
    /// Failed to query aggregate store statistics.
    #[error(transparent)]
    Stats(#[from] StoreStatsError),
    /// Failed to query sidebar folder and feed metadata.
    #[error(transparent)]
    Sidebar(#[from] SidebarSummaryError),
}

/// Error returned when purging a specific feed from a target user's store.
#[derive(Debug, Error)]
pub enum AdminPurgeFeedError {
    /// Failed to verify whether the target user exists.
    #[error(transparent)]
    List(#[from] ListUsersError),
    /// Target user does not exist.
    #[error("user '{username}' not found")]
    UserNotFound {
        /// Requested username.
        username: Username,
    },
    /// Failed to open the target user's store.
    #[error(transparent)]
    OpenStore(#[from] OpenUserStoreError),
    /// Purging the feed failed inside the user's store.
    #[error(transparent)]
    Purge(#[from] PurgeFeedError),
}

/// Error returned when clearing all entries from a target user's store.
#[derive(Debug, Error)]
pub enum AdminClearEntriesError {
    /// Failed to verify whether the target user exists.
    #[error(transparent)]
    List(#[from] ListUsersError),
    /// Target user does not exist.
    #[error("user '{username}' not found")]
    UserNotFound {
        /// Requested username.
        username: Username,
    },
    /// Failed to open the target user's store.
    #[error(transparent)]
    OpenStore(#[from] OpenUserStoreError),
    /// Clearing entries failed inside the user's store.
    #[error(transparent)]
    Clear(#[from] ClearEntriesError),
}

/// Error returned when permanently deleting a user's isolated store directory.
#[derive(Debug, Error)]
pub enum DeleteUserError {
    /// Background filesystem removal task failed to complete.
    #[error("failed to execute user directory removal task")]
    Join(#[from] tokio::task::JoinError),
    /// Removing the user's directory from disk failed.
    #[error("failed to remove user directory {}", path.display())]
    RemoveDir {
        /// Target user data directory.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
}

/// Aggregate summary of a single isolated user store for the admin dashboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserSummary {
    /// Normalized username.
    pub username: Username,
    /// Whether this user is the configured instance administrator.
    pub is_admin: bool,
    /// Aggregate feed, folder, entry, and unread counts.
    pub stats: StoreStats,
    /// Total size in bytes of files under this user's data directory.
    pub disk_bytes: u64,
}

/// Detailed view of a single user store including per-feed sidebar metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserDetail {
    /// Aggregate user store summary.
    pub summary: UserSummary,
    /// Full folder and feed breakdown with unread/new counts and health metadata.
    pub sidebar: SidebarSummary,
}

/// Thread-safe registry lazily opening one isolated [`Store`] and [`ReaderService`] per user.
#[derive(Debug)]
pub struct UserStoreManager {
    users_root: PathBuf,
    poller_config: PollerConfig,
    retention_policy: RetentionPolicy,
    http_client: FeedHttpClient,
    fetch_cache: Arc<SharedFetchCache>,
    triage: Arc<TriageEngine>,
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
            fetch_cache: Arc::new(SharedFetchCache::new()),
            triage: Arc::new(TriageEngine::tier0_only()),
            stores: RwLock::new(BTreeMap::new()),
            open_lock: Mutex::new(()),
        })
    }

    /// Configures a shared [`TriageEngine`] reused across all per-user [`ReaderService`] handles.
    #[must_use]
    pub fn with_triage(mut self, triage: Arc<TriageEngine>) -> Self {
        self.triage = triage;
        self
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
        let service = Arc::new(
            ReaderService::new(
                store,
                self.http_client.clone(),
                self.poller_config,
                self.retention_policy,
            )
            .with_fetch_cache(Arc::clone(&self.fetch_cache))
            .with_triage(Arc::clone(&self.triage)),
        );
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

    /// Returns `true` when `username` exists as a loaded store or valid directory on disk.
    ///
    /// Never auto-provisions a store for a missing user.
    ///
    /// # Errors
    /// Returns [`ListUsersError`] if `users_root` exists but cannot be read.
    pub async fn user_exists(&self, username: &Username) -> Result<bool, ListUsersError> {
        Ok(self.discover_usernames().await?.contains(username))
    }

    /// Recursively sums file sizes under `users_root/<username>/`, returning `0` if absent or
    /// unreadable. Symlinks are skipped.
    pub async fn disk_usage_bytes(&self, username: &Username) -> u64 {
        let dir = self.users_root.join(username.as_str());
        tokio::task::spawn_blocking(move || sum_dir_bytes(&dir))
            .await
            .unwrap_or(0)
    }

    /// Returns summary statistics and disk usage for all discovered users, sorted alphabetically.
    ///
    /// # Errors
    /// Returns [`AdminUsersError`] if enumerating users, opening a store, or querying counts fails.
    pub async fn list_user_summaries(
        &self,
        admin_user: Option<&Username>,
    ) -> Result<Vec<UserSummary>, AdminUsersError> {
        let usernames = self.discover_usernames().await?;
        let mut summaries = Vec::with_capacity(usernames.len());
        for username in usernames {
            let service = self.service_for_user(&username).await?;
            summaries.push(
                self.build_user_summary(&username, &service, admin_user)
                    .await?,
            );
        }
        Ok(summaries)
    }

    /// Returns summary statistics and disk usage for `target`, or `Ok(None)` if not found.
    ///
    /// Never auto-provisions a store for a missing user.
    ///
    /// # Errors
    /// Returns [`AdminUsersError`] if checking existence, opening the store, or querying fails.
    pub async fn user_summary(
        &self,
        target: &Username,
        admin_user: Option<&Username>,
    ) -> Result<Option<UserSummary>, AdminUsersError> {
        if !self.user_exists(target).await? {
            return Ok(None);
        }
        let service = self.service_for_user(target).await?;
        self.build_user_summary(target, &service, admin_user)
            .await
            .map(Some)
    }

    /// Returns detailed summary and sidebar metadata for `target`, or `Ok(None)` if not found.
    ///
    /// Never auto-provisions a store for a missing user.
    ///
    /// # Errors
    /// Returns [`AdminUsersError`] if checking existence, opening the store, or querying fails.
    pub async fn user_detail(
        &self,
        target: &Username,
        admin_user: Option<&Username>,
    ) -> Result<Option<UserDetail>, AdminUsersError> {
        if !self.user_exists(target).await? {
            return Ok(None);
        }
        let service = self.service_for_user(target).await?;
        let summary = self
            .build_user_summary(target, &service, admin_user)
            .await?;
        let sidebar = service.store().sidebar_summary().await?;
        Ok(Some(UserDetail { summary, sidebar }))
    }

    /// Permanently removes a feed and its stored entries/search hits from `target`'s store.
    ///
    /// Never auto-provisions a store for a missing user.
    ///
    /// # Errors
    /// Returns [`AdminPurgeFeedError`] if `target` does not exist, opening fails, or purging fails.
    pub async fn purge_user_feed(
        &self,
        target: &Username,
        feed_id: FeedId,
    ) -> Result<PurgeFeedStats, AdminPurgeFeedError> {
        if !self.user_exists(target).await? {
            return Err(AdminPurgeFeedError::UserNotFound {
                username: target.clone(),
            });
        }
        let service = self.service_for_user(target).await?;
        Ok(service.store().purge_feed(feed_id).await?)
    }

    /// Removes all stored entries and search hits from `target`'s store while preserving
    /// subscriptions and folders.
    ///
    /// Never auto-provisions a store for a missing user.
    ///
    /// # Errors
    /// Returns [`AdminClearEntriesError`] if `target` does not exist, opening fails, or clearing
    /// fails.
    pub async fn clear_user_entries(
        &self,
        target: &Username,
    ) -> Result<ClearEntriesStats, AdminClearEntriesError> {
        if !self.user_exists(target).await? {
            return Err(AdminClearEntriesError::UserNotFound {
                username: target.clone(),
            });
        }
        let service = self.service_for_user(target).await?;
        Ok(service.store().clear_all_entries().await?)
    }

    /// Evicts `target`'s cached [`ReaderService`] and removes its data directory from disk.
    ///
    /// Returns `Ok(true)` if the directory was removed, or `Ok(false)` if it did not exist.
    ///
    /// # Errors
    /// Returns [`DeleteUserError`] if removing the directory fails or the task panics.
    pub async fn delete_user(&self, target: &Username) -> Result<bool, DeleteUserError> {
        let _open_guard = self.open_lock.lock().await;
        // Drop the cached service handle so Turso and Tantivy close open files before removal.
        let evicted = self.stores.write().await.remove(target);
        drop(evicted);

        let dir = self.users_root.join(target.as_str());
        tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(&dir) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(DeleteUserError::RemoveDir { path: dir, source }),
        })
        .await?
    }

    async fn build_user_summary(
        &self,
        username: &Username,
        service: &ReaderService,
        admin_user: Option<&Username>,
    ) -> Result<UserSummary, AdminUsersError> {
        let stats = service.store().stats().await?;
        let disk_bytes = self.disk_usage_bytes(username).await;
        Ok(UserSummary {
            username: username.clone(),
            is_admin: admin_user == Some(username),
            stats,
            disk_bytes,
        })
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
        self.triage.maybe_unload_idle();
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

fn sum_dir_bytes(root: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    entries.flatten().fold(0u64, |acc, entry| {
        let Ok(file_type) = entry.file_type() else {
            return acc;
        };
        if file_type.is_symlink() {
            acc
        } else if file_type.is_dir() {
            acc.saturating_add(sum_dir_bytes(&entry.path()))
        } else if file_type.is_file() {
            let size = entry.metadata().map_or(0, |meta| meta.len());
            acc.saturating_add(size)
        } else {
            acc
        }
    })
}
