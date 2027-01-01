//! High-level application service coordinating discovery, fetching, ingestion, and background polling.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use thiserror::Error;
use tokio::sync::{Semaphore, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{self, MissedTickBehavior};

use crate::cache::{CachedArticle, CachedFeedFetch, SharedFetchCache};
use crate::content::{ExtractArticleError, extract_full_article};
use crate::db::{
    FilterSeenEntriesError, IngestEntriesError, ListFeedsError, ListTriageRulesError, PruneError,
    QueryStreamError, RecordPollError, SaveFullTextError, Store, SubscribeFeedError,
    UpdateEntryTriageError, UpdateFeedError, UpdateFeedUrlError,
};
use crate::discovery::{DiscoverFeedsError, DiscoveredFeed, discover_feeds};
use crate::domain::{
    ClassifierStatus, EntryId, Feed, FeedId, FeedTitle, FeedUpdate, FeedUrl, FilterState, FolderId,
    FullTextMode, NewFeed, PollSuccess, PruneStats, ReapplyTriageStats, RetentionPolicy,
    StreamEntry, SubscribeFailureKind, SubscribeJobId, SubscribeJobSnapshot, SubscribeJobStatus,
    SubscribeProgress, SubscribeStage, UnixMillis,
};
use crate::fetch::{
    BuildHttpClientError, FeedFetchOutcome, FeedHttpClient, FeedHttpClientConfig, FetchPageError,
    FetchedFeed, ParseFeedError, parse_feed,
};
use crate::poller::{PollerConfig, compute_next_poll_at};
use crate::triage::{TriageEngine, TriageInput};

const MAX_DUE_BATCH: u32 = 256;
const POLL_TICK_CAP: Duration = Duration::from_secs(60);
const SUBSCRIBE_JOB_TTL: Duration = Duration::from_secs(300);
const MAX_FINISHED_SUBSCRIBE_JOBS: usize = 32;

#[derive(Debug)]
struct SubscribeJobEntry {
    snapshot: SubscribeJobSnapshot,
    updated_at: Instant,
}

/// Result of subscribing to a feed and immediately performing its initial refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscribeOutcome {
    /// Persisted feed subscription (reflecting any redirect or initial poll status).
    pub feed: Feed,
    /// Outcome of the immediate initial fetch.
    pub refresh: RefreshOutcome,
}

/// Result of refreshing a single feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshOutcome {
    /// Feed that was refreshed.
    pub feed_id: FeedId,
    /// Outcome status.
    pub status: RefreshStatus,
}

/// Detailed status of a single feed refresh attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshStatus {
    /// HTTP `200` with parsed feed entries ingested.
    Updated {
        /// Number of new entries inserted into the store.
        entries_added: usize,
        /// Number of newly ingested entries that had full text auto-extracted.
        full_text_extracted: usize,
        /// New canonical feed URL if a permanent redirect (`301`/`308`) occurred.
        redirected_to: Option<FeedUrl>,
    },
    /// HTTP `304 Not Modified`.
    NotModified {
        /// New canonical feed URL if a permanent redirect (`301`/`308`) occurred.
        redirected_to: Option<FeedUrl>,
    },
    /// Fetch or parse failed; failure count incremented and backoff scheduled.
    Failed {
        /// Human-readable error message stored on the feed.
        error: String,
        /// Scheduled next retry timestamp.
        next_poll_at: UnixMillis,
    },
}

/// Error returned when subscribing to a feed via [`ReaderService::subscribe`].
#[derive(Debug, Error)]
pub enum SubscribeError {
    /// Persisting the subscription failed.
    #[error(transparent)]
    Store(#[from] SubscribeFeedError),
    /// Persisting the initial custom title override failed.
    #[error(transparent)]
    CustomTitle(#[from] UpdateFeedError),
    /// Immediate initial refresh failed unexpectedly at the storage layer.
    #[error(transparent)]
    Refresh(#[from] RefreshFeedError),
}

/// Status snapshot of an asynchronous background "Refresh all feeds" job.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RefreshJobStatus {
    /// No background refresh has run since server startup.
    #[default]
    Idle,
    /// A refresh-all job is currently executing.
    Running {
        /// Timestamp when the job started.
        started_at: UnixMillis,
    },
    /// The most recent refresh-all job finished.
    Completed {
        /// Timestamp when the job completed.
        finished_at: UnixMillis,
        /// Total new entries inserted across all feeds.
        entries_added: usize,
        /// Number of feeds that failed to fetch or parse.
        failed: usize,
        /// Total number of feeds processed.
        feeds_total: usize,
    },
    /// The most recent refresh-all job aborted with a fatal error.
    Failed {
        /// Timestamp when the job failed.
        finished_at: UnixMillis,
        /// Human-readable error message.
        error: String,
    },
}

/// Error returned when refreshing a single feed fails at the storage layer.
///
/// Network, HTTP status, and feed-parse failures are captured inside
/// [`RefreshStatus::Failed`] and persisted as poll backoff state instead of
/// failing the refresh call.
#[derive(Debug, Error)]
pub enum RefreshFeedError {
    /// Target feed does not exist or was unsubscribed.
    #[error("feed {feed_id} not found")]
    NotFound {
        /// Missing feed ID.
        feed_id: FeedId,
    },
    /// Reading the feed row failed.
    #[error(transparent)]
    LoadFeed(#[from] ListFeedsError),
    /// Checking which entries were already ingested or pruned failed.
    #[error(transparent)]
    FilterSeen(#[from] FilterSeenEntriesError),
    /// Loading active triage rules failed.
    #[error(transparent)]
    LoadRules(#[from] ListTriageRulesError),
    /// Ingesting parsed entries failed.
    #[error(transparent)]
    Ingest(#[from] IngestEntriesError),
    /// Updating poll state failed.
    #[error(transparent)]
    RecordPoll(#[from] RecordPollError),
    /// Updating the feed URL on permanent redirect failed.
    #[error(transparent)]
    RedirectUpdate(#[from] UpdateFeedUrlError),
    /// Blocking feed parse worker task panicked or was cancelled.
    #[error("feed parse worker task failed")]
    TaskJoin(#[from] tokio::task::JoinError),
}

/// Error returned when listing feeds for a batch refresh fails.
#[derive(Debug, Error)]
pub enum RefreshAllError {
    /// Listing active or due feeds failed.
    #[error(transparent)]
    ListFeeds(#[from] ListFeedsError),
    /// Refreshing an individual feed hit a fatal storage error.
    #[error(transparent)]
    Refresh(#[from] RefreshFeedError),
}

/// Error returned when fetching and caching full article text for an entry fails.
#[derive(Debug, Error)]
pub enum FetchFullTextError {
    /// Target entry does not exist (or its parent feed was deleted).
    #[error("entry {entry_id} not found")]
    NotFound {
        /// Missing entry ID.
        entry_id: EntryId,
    },
    /// Entry has no canonical article URL to fetch.
    #[error("entry {entry_id} has no article URL")]
    MissingUrl {
        /// Entry ID lacking a URL.
        entry_id: EntryId,
    },
    /// Reading the entry from the store failed.
    #[error(transparent)]
    Query(#[from] QueryStreamError),
    /// Downloading the article HTML failed.
    #[error(transparent)]
    Fetch(#[from] FetchPageError),
    /// Readability extraction failed or returned no content.
    #[error(transparent)]
    Extract(#[from] ExtractArticleError),
    /// Persisting the extracted full text or refreshing Tantivy failed.
    #[error(transparent)]
    Save(#[from] SaveFullTextError),
    /// Blocking Readability worker task panicked or was cancelled.
    #[error("full-text extraction worker task failed")]
    TaskJoin(#[from] tokio::task::JoinError),
}

/// Error returned when reapplying triage rules to existing entries fails.
#[derive(Debug, Error)]
pub enum ReapplyTriageError {
    /// Loading active triage rules failed.
    #[error(transparent)]
    LoadRules(#[from] ListTriageRulesError),
    /// Querying recent entries failed.
    #[error(transparent)]
    QueryEntries(#[from] QueryStreamError),
    /// Persisting an updated entry triage decision failed.
    #[error(transparent)]
    UpdateEntry(#[from] UpdateEntryTriageError),
}

/// Application service coordinating discovery, HTTP polling, sanitization, full-text extraction, and pruning.
#[derive(Debug)]
pub struct ReaderService {
    store: Arc<Store>,
    client: FeedHttpClient,
    poller_config: PollerConfig,
    retention: RetentionPolicy,
    triage: Arc<TriageEngine>,
    fetch_cache: Arc<SharedFetchCache>,
    refresh_status: Mutex<RefreshJobStatus>,
    subscribe_jobs: Mutex<HashMap<SubscribeJobId, SubscribeJobEntry>>,
}

impl ReaderService {
    /// Creates a new [`ReaderService`] with explicit dependencies and configuration.
    #[must_use]
    pub fn new(
        store: Arc<Store>,
        client: FeedHttpClient,
        poller_config: PollerConfig,
        retention: RetentionPolicy,
    ) -> Self {
        Self {
            store,
            client,
            poller_config,
            retention,
            triage: Arc::new(TriageEngine::tier0_only()),
            fetch_cache: Arc::new(SharedFetchCache::new()),
            refresh_status: Mutex::new(RefreshJobStatus::Idle),
            subscribe_jobs: Mutex::new(HashMap::new()),
        }
    }

    /// Replaces the entry triage engine used during polling and rule reapplication.
    #[must_use]
    pub fn with_triage(mut self, triage: Arc<TriageEngine>) -> Self {
        self.triage = triage;
        self
    }

    /// Replaces the shared feed-fetch and Readability extraction cache.
    #[must_use]
    pub fn with_fetch_cache(mut self, fetch_cache: Arc<SharedFetchCache>) -> Self {
        self.fetch_cache = fetch_cache;
        self
    }

    /// Returns the runtime status of the configured triage classifier backend.
    #[must_use]
    pub fn triage_status(&self) -> ClassifierStatus {
        self.triage.status()
    }

    /// Creates a [`ReaderService`] using default polling, HTTP, and retention policies.
    ///
    /// # Errors
    /// Returns [`BuildHttpClientError`] if the underlying HTTP client cannot be constructed.
    pub fn with_defaults(store: Arc<Store>) -> Result<Self, BuildHttpClientError> {
        let poller_config = PollerConfig::default();
        let http_config = FeedHttpClientConfig {
            timeout: poller_config.request_timeout,
            max_body_bytes: poller_config.max_body_bytes,
            ..FeedHttpClientConfig::default()
        };
        let client = FeedHttpClient::new(http_config)?;
        Ok(Self::new(
            store,
            client,
            poller_config,
            RetentionPolicy::default(),
        ))
    }

    /// Returns a reference to the underlying [`Store`].
    #[must_use]
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Discovers valid RSS, Atom, or JSON Feeds from a user-supplied URL or website.
    ///
    /// # Errors
    /// Returns [`DiscoverFeedsError`] if the URL is invalid, unreachable, or exposes no feeds.
    pub async fn discover_feeds(
        &self,
        raw_input: &str,
    ) -> Result<Vec<DiscoveredFeed>, DiscoverFeedsError> {
        discover_feeds(&self.client, raw_input).await
    }

    /// Subscribes to `url` and immediately executes an initial fetch so entries are populated.
    ///
    /// # Errors
    /// Returns [`SubscribeError`] if creating the subscription or persisting initial poll state fails.
    pub async fn subscribe(
        &self,
        url: FeedUrl,
        custom_title: Option<FeedTitle>,
        folder_id: Option<FolderId>,
        full_text_mode: FullTextMode,
    ) -> Result<SubscribeOutcome, SubscribeError> {
        self.subscribe_with_progress(url, custom_title, folder_id, full_text_mode, |_| {})
            .await
    }

    /// Subscribes to `url`, runs its initial fetch, and reports monotonic [`SubscribeProgress`]
    /// updates to `on_progress`.
    ///
    /// # Errors
    /// Returns [`SubscribeError`] if creating the subscription or persisting initial poll state fails.
    pub async fn subscribe_with_progress<F>(
        &self,
        url: FeedUrl,
        custom_title: Option<FeedTitle>,
        folder_id: Option<FolderId>,
        full_text_mode: FullTextMode,
        mut on_progress: F,
    ) -> Result<SubscribeOutcome, SubscribeError>
    where
        F: FnMut(SubscribeProgress) + Send,
    {
        on_progress(SubscribeProgress {
            stage: SubscribeStage::Saving,
            percent: 5,
            current: None,
            total: None,
            detail: "Saving feed subscription…".to_owned(),
        });

        let title =
            FeedTitle::from_optional_or_url(custom_title.as_ref().map(FeedTitle::as_str), &url);
        let feed = self
            .store
            .subscribe_feed(
                NewFeed {
                    feed_url: url,
                    site_url: None,
                    title,
                    folder_id,
                    full_text_mode,
                },
                UnixMillis::now(),
            )
            .await?;

        if let Some(override_title) = custom_title {
            self.store
                .update_feed(
                    feed.id,
                    FeedUpdate {
                        custom_title: Some(override_title),
                        folder_id,
                        full_text_mode,
                    },
                    UnixMillis::now(),
                )
                .await?;
        }

        let refresh = self
            .refresh_feed_with_progress(feed.id, true, &mut on_progress)
            .await?;
        let updated_feed = self
            .store
            .feed(feed.id)
            .await
            .map_err(RefreshFeedError::from)?
            .unwrap_or(feed);

        let completed_detail = match &refresh.status {
            RefreshStatus::Updated { entries_added, .. } => {
                format_subscribed_detail(*entries_added)
            }
            RefreshStatus::NotModified { .. } => "Subscribed — feed is up to date".to_owned(),
            RefreshStatus::Failed { error, .. } => {
                format!("Subscribed (initial fetch failed: {error})")
            }
        };
        on_progress(SubscribeProgress {
            stage: SubscribeStage::Completed,
            percent: 100,
            current: None,
            total: None,
            detail: completed_detail,
        });

        Ok(SubscribeOutcome {
            feed: updated_feed,
            refresh,
        })
    }

    /// Starts subscribing to `url` on a background Tokio task and returns its initial job snapshot.
    #[must_use]
    pub fn start_subscribe_job(
        self: &Arc<Self>,
        url: FeedUrl,
        custom_title: Option<FeedTitle>,
        folder_id: Option<FolderId>,
        full_text_mode: FullTextMode,
    ) -> SubscribeJobSnapshot {
        let job_id = SubscribeJobId::new();
        let initial_progress = SubscribeProgress {
            stage: SubscribeStage::Saving,
            percent: 5,
            current: None,
            total: None,
            detail: "Saving feed subscription…".to_owned(),
        };
        let snapshot = SubscribeJobSnapshot {
            job_id,
            status: SubscribeJobStatus::Running {
                progress: initial_progress,
            },
        };
        self.record_subscribe_job(snapshot.clone());

        let service = Arc::clone(self);
        tokio::spawn(async move {
            let service_for_progress = Arc::clone(&service);
            let result = service
                .subscribe_with_progress(url, custom_title, folder_id, full_text_mode, |progress| {
                    // Avoid exposing a transient Running/Completed pair before the terminal state lands.
                    if progress.stage == SubscribeStage::Completed {
                        return;
                    }
                    service_for_progress.record_subscribe_job(SubscribeJobSnapshot {
                        job_id,
                        status: SubscribeJobStatus::Running { progress },
                    });
                })
                .await;

            let terminal_status = match result {
                Ok(outcome) => {
                    let (entries_added, full_text_extracted, fetch_error) =
                        match outcome.refresh.status {
                            RefreshStatus::Updated {
                                entries_added,
                                full_text_extracted,
                                ..
                            } => (entries_added, full_text_extracted, None),
                            RefreshStatus::NotModified { .. } => (0, 0, None),
                            RefreshStatus::Failed { error, .. } => (0, 0, Some(error)),
                        };
                    let detail = fetch_error.as_ref().map_or_else(
                        || format_subscribed_detail(entries_added),
                        |error| format!("Subscribed (initial fetch failed: {error})"),
                    );
                    SubscribeJobStatus::Completed {
                        feed: Box::new(outcome.feed),
                        entries_added,
                        full_text_extracted,
                        fetch_error,
                        progress: SubscribeProgress {
                            stage: SubscribeStage::Completed,
                            percent: 100,
                            current: None,
                            total: None,
                            detail,
                        },
                    }
                }
                Err(err) => {
                    let error = err.to_string();
                    let kind = classify_subscribe_error(&err);
                    let last_percent =
                        service
                            .subscribe_job_status(job_id)
                            .map_or(5, |snap| match snap.status {
                                SubscribeJobStatus::Running { progress }
                                | SubscribeJobStatus::Completed { progress, .. }
                                | SubscribeJobStatus::Failed { progress, .. } => progress.percent,
                            });
                    SubscribeJobStatus::Failed {
                        progress: SubscribeProgress {
                            stage: SubscribeStage::Failed,
                            percent: last_percent,
                            current: None,
                            total: None,
                            detail: error.clone(),
                        },
                        error,
                        kind,
                    }
                }
            };
            service.triage.maybe_unload_idle();
            service.record_subscribe_job(SubscribeJobSnapshot {
                job_id,
                status: terminal_status,
            });
        });

        snapshot
    }

    /// Returns the latest snapshot for a background subscribe job, if still retained.
    #[must_use]
    pub fn subscribe_job_status(&self, job_id: SubscribeJobId) -> Option<SubscribeJobSnapshot> {
        let mut jobs = self
            .subscribe_jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune_subscribe_jobs(&mut jobs, Instant::now());
        jobs.get(&job_id).map(|entry| entry.snapshot.clone())
    }

    fn record_subscribe_job(&self, snapshot: SubscribeJobSnapshot) {
        let now = Instant::now();
        let job_id = snapshot.job_id;
        let entry = SubscribeJobEntry {
            snapshot,
            updated_at: now,
        };
        store_subscribe_job(
            &mut self
                .subscribe_jobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            job_id,
            entry,
            now,
        );
    }

    /// Immediately refreshes a single feed, bypassing backoff schedules.
    ///
    /// Handles `304 Not Modified`, permanent redirects (`301`/`308`), entry ingestion,
    /// optional automatic Readability extraction, and failure backoff persistence.
    ///
    /// # Errors
    /// Returns [`RefreshFeedError`] if the feed is missing or database persistence fails.
    pub async fn refresh_feed(&self, feed_id: FeedId) -> Result<RefreshOutcome, RefreshFeedError> {
        let mut noop = |_| {};
        self.refresh_feed_with_progress(feed_id, false, &mut noop)
            .await
    }

    async fn refresh_feed_with_progress<F>(
        &self,
        feed_id: FeedId,
        use_cache: bool,
        on_progress: &mut F,
    ) -> Result<RefreshOutcome, RefreshFeedError>
    where
        F: FnMut(SubscribeProgress) + Send,
    {
        let feed = self
            .store
            .feed(feed_id)
            .await?
            .ok_or(RefreshFeedError::NotFound { feed_id })?;
        let now = UnixMillis::now();
        let base_interval = feed
            .poll_interval_secs
            .map_or(self.poller_config.default_interval, Duration::from_secs);

        on_progress(SubscribeProgress {
            stage: SubscribeStage::Fetching,
            percent: 15,
            current: None,
            total: None,
            detail: "Fetching feed…".to_owned(),
        });

        if use_cache && let Some(cached) = self.fetch_cache.cached_feed(&feed.feed_url) {
            return self
                .handle_cached_feed(&feed, cached, base_interval, now, on_progress)
                .await;
        }

        let fetch_result = self
            .client
            .fetch_feed(
                &feed.feed_url,
                feed.etag.as_deref(),
                feed.last_modified.as_deref(),
            )
            .await;

        let outcome = match fetch_result {
            Ok(outcome) => outcome,
            Err(err) => {
                let next_failures = feed.consecutive_failures.saturating_add(1);
                let next_poll_at = compute_next_poll_at(
                    now,
                    base_interval,
                    next_failures,
                    err.retry_after(),
                    None,
                );
                let message = err.to_string();
                self.store
                    .record_poll_failure(feed_id, &message, now, next_poll_at)
                    .await?;
                return Ok(RefreshOutcome {
                    feed_id,
                    status: RefreshStatus::Failed {
                        error: message,
                        next_poll_at,
                    },
                });
            }
        };

        match outcome {
            FeedFetchOutcome::NotModified {
                etag,
                last_modified,
                cache_max_age,
                permanent_redirect,
            } => {
                self.handle_not_modified_feed(
                    &feed,
                    etag,
                    last_modified,
                    cache_max_age,
                    permanent_redirect,
                    base_interval,
                    now,
                )
                .await
            }
            FeedFetchOutcome::Updated(fetched) => {
                self.handle_updated_feed(&feed, fetched, base_interval, now, on_progress)
                    .await
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "keeps refresh_feed_with_progress focused and concise"
    )]
    async fn handle_not_modified_feed(
        &self,
        feed: &Feed,
        etag: Option<String>,
        last_modified: Option<String>,
        cache_max_age: Option<Duration>,
        permanent_redirect: Option<FeedUrl>,
        base_interval: Duration,
        now: UnixMillis,
    ) -> Result<RefreshOutcome, RefreshFeedError> {
        let redirected_to = self
            .apply_permanent_redirect(feed, permanent_redirect, now)
            .await?;
        self.fetch_cache.touch_feed_validators(
            &feed.feed_url,
            etag.as_deref(),
            last_modified.as_deref(),
            cache_max_age,
        );
        if let Some(new_url) = &redirected_to {
            self.fetch_cache.touch_feed_validators(
                new_url,
                etag.as_deref(),
                last_modified.as_deref(),
                cache_max_age,
            );
        }
        let next_poll_at = compute_next_poll_at(now, base_interval, 0, None, cache_max_age);
        self.store
            .record_poll_not_modified(
                feed.id,
                &PollSuccess {
                    etag,
                    last_modified,
                    fetched_at: now,
                    next_poll_at,
                },
            )
            .await?;
        Ok(RefreshOutcome {
            feed_id: feed.id,
            status: RefreshStatus::NotModified { redirected_to },
        })
    }

    async fn handle_cached_feed<F>(
        &self,
        feed: &Feed,
        cached: CachedFeedFetch,
        base_interval: Duration,
        now: UnixMillis,
        on_progress: &mut F,
    ) -> Result<RefreshOutcome, RefreshFeedError>
    where
        F: FnMut(SubscribeProgress) + Send,
    {
        let redirected_to = self
            .apply_permanent_redirect(feed, cached.permanent_redirect.clone(), now)
            .await?;
        let validators_match = feed.last_success_at.is_some()
            && ((cached.etag.is_some() && cached.etag == feed.etag)
                || (cached.last_modified.is_some() && cached.last_modified == feed.last_modified));
        if validators_match {
            let next_poll_at =
                compute_next_poll_at(now, base_interval, 0, None, cached.cache_max_age);
            self.store
                .record_poll_not_modified(
                    feed.id,
                    &PollSuccess {
                        etag: cached.etag,
                        last_modified: cached.last_modified,
                        fetched_at: now,
                        next_poll_at,
                    },
                )
                .await?;
            return Ok(RefreshOutcome {
                feed_id: feed.id,
                status: RefreshStatus::NotModified { redirected_to },
            });
        }

        on_progress(SubscribeProgress {
            stage: SubscribeStage::Parsing,
            percent: 28,
            current: None,
            total: None,
            detail: "Parsing feed entries…".to_owned(),
        });
        self.ingest_parsed_feed(
            feed,
            &cached.parsed,
            cached.etag,
            cached.last_modified,
            cached.cache_max_age,
            cached.fetched_at,
            redirected_to,
            base_interval,
            on_progress,
        )
        .await
    }

    async fn handle_updated_feed<F>(
        &self,
        feed: &Feed,
        fetched: FetchedFeed,
        base_interval: Duration,
        now: UnixMillis,
        on_progress: &mut F,
    ) -> Result<RefreshOutcome, RefreshFeedError>
    where
        F: FnMut(SubscribeProgress) + Send,
    {
        on_progress(SubscribeProgress {
            stage: SubscribeStage::Parsing,
            percent: 28,
            current: None,
            total: None,
            detail: "Parsing feed entries…".to_owned(),
        });

        let redirected_to = self
            .apply_permanent_redirect(feed, fetched.permanent_redirect, now)
            .await?;
        let canonical_url = redirected_to.as_ref().unwrap_or(&feed.feed_url).clone();
        let fetched_bytes = fetched.bytes;
        let fetched_at = fetched.fetched_at;
        let parsed = tokio::task::spawn_blocking(move || {
            parse_feed(&fetched_bytes, &canonical_url, fetched_at)
        })
        .await?;
        let parsed = match parsed {
            Ok(parsed) => Arc::new(parsed),
            Err(err) => {
                return self
                    .record_parse_failure(feed, base_interval, err, now)
                    .await;
            }
        };

        self.fetch_cache.insert_feed(
            &feed.feed_url,
            CachedFeedFetch {
                parsed: Arc::clone(&parsed),
                permanent_redirect: redirected_to.clone(),
                etag: fetched.etag.clone(),
                last_modified: fetched.last_modified.clone(),
                cache_max_age: fetched.cache_max_age,
                fetched_at: fetched.fetched_at,
            },
        );

        self.ingest_parsed_feed(
            feed,
            &parsed,
            fetched.etag,
            fetched.last_modified,
            fetched.cache_max_age,
            fetched.fetched_at,
            redirected_to,
            base_interval,
            on_progress,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared ingestion path avoids duplicating metadata, full-text, and poll persistence"
    )]
    async fn ingest_parsed_feed<F>(
        &self,
        feed: &Feed,
        parsed: &crate::fetch::ParsedFeed,
        etag: Option<String>,
        last_modified: Option<String>,
        cache_max_age: Option<Duration>,
        fetched_at: UnixMillis,
        redirected_to: Option<FeedUrl>,
        base_interval: Duration,
        on_progress: &mut F,
    ) -> Result<RefreshOutcome, RefreshFeedError>
    where
        F: FnMut(SubscribeProgress) + Send,
    {
        self.store
            .update_feed_metadata(feed.id, &parsed.title, parsed.site_url.as_ref(), fetched_at)
            .await?;

        let fetches_on_poll = feed.full_text_mode.fetches_on_poll();
        let inserted_ids = self
            .ingest_new_entries(feed.id, &parsed.entries, fetches_on_poll, on_progress)
            .await?;
        let entries_added = inserted_ids.len();

        let mut full_text_extracted = 0usize;
        if fetches_on_poll && !inserted_ids.is_empty() {
            let total = inserted_ids.len();
            for (idx, entry_id) in inserted_ids.into_iter().enumerate() {
                // Best-effort auto-extraction: individual article errors must not fail the feed poll.
                if self.fetch_entry_full_text(entry_id).await.is_ok() {
                    full_text_extracted = full_text_extracted.saturating_add(1);
                }
                let current = idx + 1;
                on_progress(SubscribeProgress {
                    stage: SubscribeStage::ExtractingFullText,
                    percent: scale_progress_percent(current, total, 78, 98),
                    current: Some(current),
                    total: Some(total),
                    detail: format!("Extracting full articles ({current} / {total})…"),
                });
            }
        }

        let next_poll_at = compute_next_poll_at(fetched_at, base_interval, 0, None, cache_max_age);
        self.store
            .record_poll_success(
                feed.id,
                &PollSuccess {
                    etag,
                    last_modified,
                    fetched_at,
                    next_poll_at,
                },
            )
            .await?;

        Ok(RefreshOutcome {
            feed_id: feed.id,
            status: RefreshStatus::Updated {
                entries_added,
                full_text_extracted,
                redirected_to,
            },
        })
    }

    async fn ingest_new_entries<F>(
        &self,
        feed_id: FeedId,
        parsed_entries: &[crate::fetch::ParsedEntry],
        fetches_on_poll: bool,
        on_progress: &mut F,
    ) -> Result<Vec<EntryId>, RefreshFeedError>
    where
        F: FnMut(SubscribeProgress) + Send,
    {
        let mut seen_in_payload = HashSet::with_capacity(parsed_entries.len());
        let candidates: Vec<_> = parsed_entries
            .iter()
            .map(|entry| entry.to_new_entry(feed_id))
            .filter(|entry| seen_in_payload.insert(entry.entry_uid.clone()))
            .collect();
        let candidate_uids: Vec<_> = candidates
            .iter()
            .map(|entry| entry.entry_uid.clone())
            .collect();
        let already_seen = self.store.filter_seen_entry_uids(&candidate_uids).await?;
        let unseen: Vec<_> = candidates
            .into_iter()
            .filter(|entry| !already_seen.contains(&entry.entry_uid))
            .collect();

        let saving_percent = if fetches_on_poll { 75 } else { 92 };
        if unseen.is_empty() {
            on_progress(SubscribeProgress {
                stage: SubscribeStage::SavingEntries,
                percent: saving_percent,
                current: None,
                total: None,
                detail: "No new entries to save".to_owned(),
            });
            return Ok(Vec::new());
        }

        let rules = self.store.list_triage_rules().await?;
        let has_enabled_rules = rules.iter().any(|rule| rule.enabled);
        let classify_end = if fetches_on_poll { 72 } else { 88 };
        let total = unseen.len();
        let mut triaged_entries = Vec::with_capacity(total);
        for (idx, new_entry) in unseen.into_iter().enumerate() {
            let decision = self
                .triage
                .classify(
                    &rules,
                    &TriageInput {
                        feed_id: new_entry.feed_id,
                        title: &new_entry.title,
                        plain_text: &new_entry.plain_text,
                        author: new_entry.author.as_deref(),
                    },
                )
                .await;
            triaged_entries.push((new_entry, decision));

            if has_enabled_rules {
                let current = idx + 1;
                on_progress(SubscribeProgress {
                    stage: SubscribeStage::Classifying,
                    percent: scale_progress_percent(current, total, 30, classify_end),
                    current: Some(current),
                    total: Some(total),
                    detail: format!("Applying filter rules ({current} / {total})…"),
                });
            }
        }

        let noun = if total == 1 { "entry" } else { "entries" };
        on_progress(SubscribeProgress {
            stage: SubscribeStage::SavingEntries,
            percent: saving_percent,
            current: None,
            total: None,
            detail: format!("Saving {total} new {noun}…"),
        });

        Ok(self.store.ingest_triaged_entries(&triaged_entries).await?)
    }

    async fn apply_permanent_redirect(
        &self,
        feed: &Feed,
        permanent_redirect: Option<FeedUrl>,
        now: UnixMillis,
    ) -> Result<Option<FeedUrl>, RefreshFeedError> {
        let Some(new_url) = permanent_redirect.filter(|u| u != &feed.feed_url) else {
            return Ok(None);
        };
        match self
            .store
            .update_feed_url_on_redirect(feed.id, &new_url, now)
            .await
        {
            Ok(()) => Ok(Some(new_url)),
            // If another feed already holds the destination URL, keep fetching without aborting.
            Err(UpdateFeedUrlError::UrlAlreadyInUse { .. }) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    async fn record_parse_failure(
        &self,
        feed: &Feed,
        base_interval: Duration,
        err: ParseFeedError,
        now: UnixMillis,
    ) -> Result<RefreshOutcome, RefreshFeedError> {
        let next_failures = feed.consecutive_failures.saturating_add(1);
        let next_poll_at = compute_next_poll_at(now, base_interval, next_failures, None, None);
        let message = err.to_string();
        self.store
            .record_poll_failure(feed.id, &message, now, next_poll_at)
            .await?;
        Ok(RefreshOutcome {
            feed_id: feed.id,
            status: RefreshStatus::Failed {
                error: message,
                next_poll_at,
            },
        })
    }

    /// Returns the status of the latest asynchronous refresh-all job.
    #[must_use]
    pub fn refresh_status(&self) -> RefreshJobStatus {
        self.refresh_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Starts refreshing all active feeds on a background Tokio task, returning immediately.
    ///
    /// If a refresh-all job is already running, returns its active status without spawning a
    /// duplicate job.
    #[must_use]
    pub fn start_refresh_all(self: &Arc<Self>) -> RefreshJobStatus {
        let mut guard = self
            .refresh_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*guard, RefreshJobStatus::Running { .. }) {
            return guard.clone();
        }
        let running = RefreshJobStatus::Running {
            started_at: UnixMillis::now(),
        };
        guard.clone_from(&running);
        drop(guard);

        let service = Arc::clone(self);
        tokio::spawn(async move {
            let next_status = match service.refresh_all_feeds().await {
                Ok(outcomes) => {
                    let feeds_total = outcomes.len();
                    let (entries_added, failed) =
                        outcomes
                            .iter()
                            .fold((0usize, 0usize), |(added, fail), o| match o.status {
                                RefreshStatus::Updated { entries_added, .. } => {
                                    (added.saturating_add(entries_added), fail)
                                }
                                RefreshStatus::NotModified { .. } => (added, fail),
                                RefreshStatus::Failed { .. } => (added, fail.saturating_add(1)),
                            });
                    RefreshJobStatus::Completed {
                        finished_at: UnixMillis::now(),
                        entries_added,
                        failed,
                        feeds_total,
                    }
                }
                Err(err) => RefreshJobStatus::Failed {
                    finished_at: UnixMillis::now(),
                    error: err.to_string(),
                },
            };
            service.triage.maybe_unload_idle();
            *service
                .refresh_status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = next_status;
        });

        running
    }

    /// Refreshes all active feeds using bounded concurrency.
    ///
    /// # Errors
    /// Returns [`RefreshAllError`] if listing feeds or persisting a feed refresh fails.
    pub async fn refresh_all_feeds(
        self: &Arc<Self>,
    ) -> Result<Vec<RefreshOutcome>, RefreshAllError> {
        let feed_ids: Vec<FeedId> = self
            .store
            .list_feeds()
            .await?
            .into_iter()
            .map(|f| f.id)
            .collect();
        self.refresh_batch(feed_ids).await
    }

    /// Polls all feeds scheduled at or before `now` using bounded concurrency.
    ///
    /// # Errors
    /// Returns [`RefreshAllError`] if listing due feeds or persisting a feed refresh fails.
    pub async fn poll_due_feeds(
        self: &Arc<Self>,
        now: UnixMillis,
    ) -> Result<Vec<RefreshOutcome>, RefreshAllError> {
        let feed_ids: Vec<FeedId> = self
            .store
            .list_due_feeds(now, MAX_DUE_BATCH)
            .await?
            .into_iter()
            .map(|f| f.id)
            .collect();
        self.refresh_batch(feed_ids).await
    }

    async fn refresh_batch(
        self: &Arc<Self>,
        feed_ids: Vec<FeedId>,
    ) -> Result<Vec<RefreshOutcome>, RefreshAllError> {
        if feed_ids.is_empty() {
            return Ok(Vec::new());
        }
        let max_conc = self.poller_config.max_concurrent_fetches.max(1);
        let semaphore = Arc::new(Semaphore::new(max_conc));
        let mut tasks = JoinSet::new();

        for feed_id in feed_ids {
            let service = Arc::clone(self);
            let sem = Arc::clone(&semaphore);
            tasks.spawn(async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    return Ok(None);
                };
                let mut noop = |_| {};
                service
                    .refresh_feed_with_progress(feed_id, true, &mut noop)
                    .await
                    .map(Some)
            });
        }

        let mut outcomes = Vec::new();
        while let Some(joined) = tasks.join_next().await {
            if let Ok(result) = joined
                && let Some(outcome) = result?
            {
                outcomes.push(outcome);
            }
        }
        Ok(outcomes)
    }

    /// Fetches `entry.url`, runs Readability + HTML sanitization, persists the result, and
    /// refreshes Tantivy full-text search.
    ///
    /// # Errors
    /// Returns [`FetchFullTextError`] if the entry is missing or lacks a URL, fetching or
    /// Readability extraction fails, or persistence fails.
    pub async fn fetch_entry_full_text(
        &self,
        entry_id: EntryId,
    ) -> Result<StreamEntry, FetchFullTextError> {
        let entry = self
            .store
            .entry(entry_id)
            .await?
            .ok_or(FetchFullTextError::NotFound { entry_id })?;
        let article_url = entry
            .url
            .ok_or(FetchFullTextError::MissingUrl { entry_id })?;

        let cached_article = if let Some(article) = self.fetch_cache.cached_article(&article_url) {
            article
        } else {
            let page = self.client.fetch_html(&article_url).await?;
            let page_body = page.body;
            let final_url = page.final_url;
            let extracted =
                tokio::task::spawn_blocking(move || extract_full_article(&page_body, &final_url))
                    .await??;
            let article = Arc::new(CachedArticle {
                html: extracted.html,
                plain_text: extracted.plain_text,
            });
            self.fetch_cache
                .insert_article(&article_url, Arc::clone(&article));
            article
        };
        self.store
            .save_full_text(
                entry_id,
                &cached_article.html,
                &cached_article.plain_text,
                UnixMillis::now(),
            )
            .await?;

        self.store
            .entry(entry_id)
            .await?
            .ok_or(FetchFullTextError::NotFound { entry_id })
    }

    /// Re-evaluates all active triage rules against up to `limit` recent entries and persists
    /// updated classifications.
    ///
    /// Newly muted entries are automatically marked read; clearing a prior triage state never
    /// marks an already-read entry unread (use [`Store::unmute_entry`] for explicit unmuting).
    ///
    /// # Errors
    /// Returns [`ReapplyTriageError`] if loading rules, querying entries, or updating entry triage
    /// state fails.
    pub async fn reapply_triage_rules(
        &self,
        feed_id: Option<FeedId>,
        limit: u32,
    ) -> Result<ReapplyTriageStats, ReapplyTriageError> {
        let rules = self.store.list_triage_rules().await?;
        let entries = self.store.recent_entries_for_triage(feed_id, limit).await?;
        let now = UnixMillis::now();
        let mut stats = ReapplyTriageStats::default();

        for entry in entries {
            let decision = self
                .triage
                .classify(
                    &rules,
                    &TriageInput {
                        feed_id: entry.feed_id,
                        title: &entry.title,
                        plain_text: &entry.plain_text,
                        author: entry.author.as_deref(),
                    },
                )
                .await;
            self.store
                .apply_entry_triage(entry.id, &decision, now)
                .await?;

            stats.evaluated = stats.evaluated.saturating_add(1);
            match decision.filter_state {
                FilterState::Muted => stats.muted = stats.muted.saturating_add(1),
                FilterState::Highlighted => {
                    stats.highlighted = stats.highlighted.saturating_add(1);
                }
                FilterState::Normal if entry.filter_state != FilterState::Normal => {
                    stats.cleared = stats.cleared.saturating_add(1);
                }
                FilterState::Normal => {}
            }
        }

        Ok(stats)
    }

    /// Runs retention pruning for read entries using the configured [`RetentionPolicy`].
    ///
    /// # Errors
    /// Returns [`PruneError`] if database pruning or Tantivy index deletion fails.
    pub async fn prune_now(&self, now: UnixMillis) -> Result<PruneStats, PruneError> {
        self.store.prune_read_entries(self.retention, now).await
    }

    /// Spawns background polling and hourly retention-pruning tasks that exit cleanly when
    /// `shutdown` transitions to `true` (or its sender is dropped).
    #[must_use]
    pub fn spawn_background_tasks(
        self: &Arc<Self>,
        mut shutdown: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        let service = Arc::clone(self);
        let poll_tick_duration = service
            .poller_config
            .default_interval
            .min(POLL_TICK_CAP)
            .max(Duration::from_millis(50));
        let prune_duration = service
            .poller_config
            .prune_interval
            .max(Duration::from_millis(50));

        tokio::spawn(async move {
            let mut poll_ticker = time::interval(poll_tick_duration);
            poll_ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let mut prune_ticker = time::interval(prune_duration);
            prune_ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

            // Consume the immediate initial tick so startup returns promptly before polling.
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
                        // Background poll errors are logged/retried on the next tick.
                        drop(service.poll_due_feeds(UnixMillis::now()).await);
                        service.triage.maybe_unload_idle();
                    }
                    _ = prune_ticker.tick() => {
                        // Retention pruning errors are retried on the next scheduled tick.
                        drop(service.prune_now(UnixMillis::now()).await);
                    }
                }
            }
        })
    }
}

fn format_subscribed_detail(entries_added: usize) -> String {
    let noun = if entries_added == 1 {
        "entry"
    } else {
        "entries"
    };
    format!("Subscribed — {entries_added} {noun} added")
}

const fn classify_subscribe_error(err: &SubscribeError) -> SubscribeFailureKind {
    match err {
        SubscribeError::Store(SubscribeFeedError::AlreadySubscribed { .. }) => {
            SubscribeFailureKind::Conflict
        }
        SubscribeError::Store(SubscribeFeedError::FolderNotFound { .. }) => {
            SubscribeFailureKind::NotFound
        }
        SubscribeError::Store(_) | SubscribeError::CustomTitle(_) | SubscribeError::Refresh(_) => {
            SubscribeFailureKind::Internal
        }
    }
}

fn scale_progress_percent(current: usize, total: usize, start: u8, end: u8) -> u8 {
    if total == 0 {
        return end;
    }
    let span = u64::from(end.saturating_sub(start));
    let cur = u64::try_from(current.min(total)).unwrap_or(u64::MAX);
    let tot = u64::try_from(total).unwrap_or(u64::MAX).max(1);
    let delta = span.saturating_mul(cur) / tot;
    u8::try_from(u64::from(start).saturating_add(delta)).unwrap_or(end)
}

fn store_subscribe_job(
    jobs: &mut HashMap<SubscribeJobId, SubscribeJobEntry>,
    job_id: SubscribeJobId,
    entry: SubscribeJobEntry,
    now: Instant,
) {
    jobs.insert(job_id, entry);
    prune_subscribe_jobs(jobs, now);
}

fn prune_subscribe_jobs(jobs: &mut HashMap<SubscribeJobId, SubscribeJobEntry>, now: Instant) {
    jobs.retain(|_, entry| {
        let is_finished = !matches!(entry.snapshot.status, SubscribeJobStatus::Running { .. });
        !is_finished || now.saturating_duration_since(entry.updated_at) <= SUBSCRIBE_JOB_TTL
    });
    let finished_count = jobs
        .values()
        .filter(|entry| !matches!(entry.snapshot.status, SubscribeJobStatus::Running { .. }))
        .count();
    if finished_count > MAX_FINISHED_SUBSCRIBE_JOBS {
        let to_remove = finished_count - MAX_FINISHED_SUBSCRIBE_JOBS;
        let mut finished_keys: Vec<_> = jobs
            .iter()
            .filter(|(_, entry)| {
                !matches!(entry.snapshot.status, SubscribeJobStatus::Running { .. })
            })
            .map(|(id, entry)| (*id, entry.updated_at))
            .collect();
        finished_keys.sort_by_key(|(_, updated_at)| *updated_at);
        for (id, _) in finished_keys.into_iter().take(to_remove) {
            jobs.remove(&id);
        }
    }
}
