//! Feed subscription lifecycle, settings updates, redirect tracking, and poll bookkeeping.

use thiserror::Error;
use turso::Value;
use turso::transaction::TransactionBehavior;

use crate::domain::{
    ArticleUrl, Feed, FeedId, FeedTitle, FeedUpdate, FeedUrl, FolderId, NewFeed, PollSuccess,
    SyncEntityType, SyncOp, UnixMillis,
};

use super::{AppendSyncEventError, RowDecodeError, Store, append_sync_event, opt_text_param, rows};

/// Error returned when subscribing to a feed fails.
#[derive(Debug, Error)]
pub enum SubscribeFeedError {
    /// An active subscription with this URL already exists.
    #[error("already subscribed to feed '{feed_url}'")]
    AlreadySubscribed {
        /// Canonical feed URL.
        feed_url: String,
    },
    /// Assigned folder does not exist or was deleted.
    #[error("folder {folder_id} not found")]
    FolderNotFound {
        /// Missing folder ID.
        folder_id: FolderId,
    },
    /// Database operation failed.
    #[error("failed to subscribe to feed")]
    Database(#[from] turso::Error),
    /// Row decoding failed while returning the subscribed feed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
    /// Failed to record the `subscribe` sync event.
    #[error("failed to record subscribe sync event")]
    SyncEvent(#[source] AppendSyncEventError),
}

/// Error returned when updating feed settings fails.
#[derive(Debug, Error)]
pub enum UpdateFeedError {
    /// Feed does not exist or was unsubscribed.
    #[error("feed {feed_id} not found")]
    NotFound {
        /// Missing feed ID.
        feed_id: FeedId,
    },
    /// Target folder does not exist or was deleted.
    #[error("folder {folder_id} not found")]
    FolderNotFound {
        /// Missing folder ID.
        folder_id: FolderId,
    },
    /// Database operation failed.
    #[error("failed to update feed")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
    /// Failed to record the `update_feed` sync event.
    #[error("failed to record update_feed sync event")]
    SyncEvent(#[source] AppendSyncEventError),
}

/// Error returned when unsubscribing from a feed fails.
#[derive(Debug, Error)]
pub enum UnsubscribeFeedError {
    /// Feed does not exist or was already unsubscribed.
    #[error("feed {feed_id} not found")]
    NotFound {
        /// Missing feed ID.
        feed_id: FeedId,
    },
    /// Database operation failed.
    #[error("failed to unsubscribe feed")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
    /// Failed to record the `unsubscribe` sync event.
    #[error("failed to record unsubscribe sync event")]
    SyncEvent(#[source] AppendSyncEventError),
}

/// Error returned when updating a feed URL after a permanent redirect fails.
#[derive(Debug, Error)]
pub enum UpdateFeedUrlError {
    /// Feed does not exist or was unsubscribed.
    #[error("feed {feed_id} not found")]
    NotFound {
        /// Missing feed ID.
        feed_id: FeedId,
    },
    /// Another feed already uses the redirected URL.
    #[error("feed URL '{new_url}' is already in use by another feed")]
    UrlAlreadyInUse {
        /// Conflicting redirected URL.
        new_url: String,
    },
    /// Database operation failed.
    #[error("failed to update feed URL on redirect")]
    Database(#[from] turso::Error),
}

/// Error returned when recording a poll result fails.
#[derive(Debug, Error)]
pub enum RecordPollError {
    /// Feed does not exist or was unsubscribed.
    #[error("feed {feed_id} not found")]
    NotFound {
        /// Missing feed ID.
        feed_id: FeedId,
    },
    /// Database operation failed.
    #[error("failed to record feed poll status")]
    Database(#[from] turso::Error),
}

/// Error returned when querying feeds fails.
#[derive(Debug, Error)]
pub enum ListFeedsError {
    /// Database query failed.
    #[error("failed to query feeds")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
}

impl Store {
    /// Subscribes to a feed (or reactivates a soft-deleted subscription) and logs a `subscribe` event.
    ///
    /// # Errors
    /// Returns [`SubscribeFeedError`] if the URL is already actively subscribed, the target folder
    /// is missing, or the database write fails.
    pub async fn subscribe_feed(
        &self,
        new_feed: NewFeed,
        now: UnixMillis,
    ) -> Result<Feed, SubscribeFeedError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        if let Some(folder_id) = new_feed.folder_id
            && !folder_exists(&tx, folder_id).await?
        {
            return Err(SubscribeFeedError::FolderNotFound { folder_id });
        }

        let feed_id_str = insert_or_reactivate_feed(&tx, &new_feed, now).await?;
        let feed_url_str = new_feed.feed_url.as_str();
        let hlc = self.next_hlc(now);
        let op = SyncOp::Subscribe {
            feed_url: new_feed.feed_url.clone(),
            title: new_feed.title.clone(),
            folder_id: new_feed.folder_id,
        };
        append_sync_event(
            &tx,
            self.device_id,
            &hlc,
            SyncEntityType::Feed,
            feed_url_str,
            &op,
        )
        .await
        .map_err(SubscribeFeedError::SyncEvent)?;

        let sql = format!(
            "SELECT {} FROM feeds WHERE id = ?1 LIMIT 1",
            rows::FEED_COLUMNS
        );
        let mut results = tx.query(&sql, [feed_id_str.as_str()]).await?;
        let feed_row = results
            .next()
            .await?
            .ok_or(turso::Error::QueryReturnedNoRows)?;
        let feed = rows::decode_feed(&feed_row)?;
        drop(results);

        tx.commit().await?;
        drop(conn);
        Ok(feed)
    }

    /// Fetches an active feed by ID.
    ///
    /// # Errors
    /// Returns [`ListFeedsError`] if querying or decoding fails.
    pub async fn feed(&self, feed_id: FeedId) -> Result<Option<Feed>, ListFeedsError> {
        let conn = self.conn.lock().await;
        let sql = format!(
            "SELECT {} FROM feeds WHERE id = ?1 AND deleted_at IS NULL LIMIT 1",
            rows::FEED_COLUMNS
        );
        let mut results = conn.query(&sql, [feed_id.to_string()]).await?;
        drop(conn);
        results
            .next()
            .await?
            .map(|row| rows::decode_feed(&row).map_err(Into::into))
            .transpose()
    }

    /// Fetches an active feed by its canonical URL.
    ///
    /// # Errors
    /// Returns [`ListFeedsError`] if querying or decoding fails.
    pub async fn feed_by_url(&self, feed_url: &FeedUrl) -> Result<Option<Feed>, ListFeedsError> {
        let conn = self.conn.lock().await;
        let sql = format!(
            "SELECT {} FROM feeds WHERE feed_url = ?1 AND deleted_at IS NULL LIMIT 1",
            rows::FEED_COLUMNS
        );
        let mut results = conn.query(&sql, [feed_url.as_str()]).await?;
        drop(conn);
        results
            .next()
            .await?
            .map(|row| rows::decode_feed(&row).map_err(Into::into))
            .transpose()
    }

    /// Lists all active feeds ordered by effective display title.
    ///
    /// # Errors
    /// Returns [`ListFeedsError`] if querying or decoding fails.
    pub async fn list_feeds(&self) -> Result<Vec<Feed>, ListFeedsError> {
        let conn = self.conn.lock().await;
        let sql = format!(
            "SELECT {} FROM feeds WHERE deleted_at IS NULL
             ORDER BY LOWER(COALESCE(custom_title, title)) ASC, feed_url ASC",
            rows::FEED_COLUMNS
        );
        let mut results = conn.query(&sql, ()).await?;
        drop(conn);
        let mut feeds = Vec::new();
        while let Some(row) = results.next().await? {
            feeds.push(rows::decode_feed(&row)?);
        }
        Ok(feeds)
    }

    /// Updates a feed's editable settings and emits an `update_feed` sync event.
    ///
    /// # Errors
    /// Returns [`UpdateFeedError`] if the feed or target folder does not exist or the write fails.
    pub async fn update_feed(
        &self,
        feed_id: FeedId,
        update: FeedUpdate,
        now: UnixMillis,
    ) -> Result<Feed, UpdateFeedError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let feed_id_str = feed_id.to_string();

        let mut existing = tx
            .query(
                "SELECT 1 FROM feeds WHERE id = ?1 AND deleted_at IS NULL LIMIT 1",
                [feed_id_str.as_str()],
            )
            .await?;
        if existing.next().await?.is_none() {
            return Err(UpdateFeedError::NotFound { feed_id });
        }
        drop(existing);

        if let Some(folder_id) = update.folder_id
            && !folder_exists(&tx, folder_id).await?
        {
            return Err(UpdateFeedError::FolderNotFound { folder_id });
        }

        let custom_title_val = opt_text_param(update.custom_title.as_ref().map(AsRef::as_ref));
        let folder_id_val = update
            .folder_id
            .map_or(Value::Null, |id| Value::Text(id.to_string()));

        tx.execute(
            "UPDATE feeds
             SET custom_title = ?1, folder_id = ?2, fetch_full_text = ?3, updated_at = ?4
             WHERE id = ?5",
            (
                custom_title_val,
                folder_id_val,
                i64::from(update.fetch_full_text),
                now.as_millis(),
                feed_id_str.as_str(),
            ),
        )
        .await?;

        let sql = format!(
            "SELECT {} FROM feeds WHERE id = ?1 LIMIT 1",
            rows::FEED_COLUMNS
        );
        let mut results = tx.query(&sql, [feed_id_str.as_str()]).await?;
        let feed_row = results
            .next()
            .await?
            .ok_or(turso::Error::QueryReturnedNoRows)?;
        let feed = rows::decode_feed(&feed_row)?;
        drop(results);

        let hlc = self.next_hlc(now);
        let op = SyncOp::UpdateFeed {
            feed_url: feed.feed_url.clone(),
            custom_title: update.custom_title,
            folder_id: update.folder_id,
            fetch_full_text: update.fetch_full_text,
        };
        append_sync_event(
            &tx,
            self.device_id,
            &hlc,
            SyncEntityType::Feed,
            feed.feed_url.as_str(),
            &op,
        )
        .await
        .map_err(UpdateFeedError::SyncEvent)?;

        tx.commit().await?;
        drop(conn);
        Ok(feed)
    }

    /// Soft-deletes a feed subscription and emits an `unsubscribe` sync event.
    ///
    /// # Errors
    /// Returns [`UnsubscribeFeedError`] if the feed is missing or the write fails.
    pub async fn unsubscribe_feed(
        &self,
        feed_id: FeedId,
        now: UnixMillis,
    ) -> Result<(), UnsubscribeFeedError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let feed_id_str = feed_id.to_string();

        let sql = format!(
            "SELECT {} FROM feeds WHERE id = ?1 AND deleted_at IS NULL LIMIT 1",
            rows::FEED_COLUMNS
        );
        let mut existing = tx.query(&sql, [feed_id_str.as_str()]).await?;
        let Some(row) = existing.next().await? else {
            return Err(UnsubscribeFeedError::NotFound { feed_id });
        };
        let feed = rows::decode_feed(&row)?;
        drop(existing);

        let now_ms = now.as_millis();
        tx.execute(
            "UPDATE feeds SET deleted_at = ?1, updated_at = ?1 WHERE id = ?2",
            (now_ms, feed_id_str.as_str()),
        )
        .await?;

        let hlc = self.next_hlc(now);
        let op = SyncOp::Unsubscribe {
            feed_url: feed.feed_url.clone(),
        };
        append_sync_event(
            &tx,
            self.device_id,
            &hlc,
            SyncEntityType::Feed,
            feed.feed_url.as_str(),
            &op,
        )
        .await
        .map_err(UnsubscribeFeedError::SyncEvent)?;

        tx.commit().await?;
        drop(conn);
        Ok(())
    }

    /// Updates a feed's canonical URL after a permanent HTTP redirect (`301`/`308`).
    ///
    /// # Errors
    /// Returns [`UpdateFeedUrlError`] if the feed does not exist, `new_url` belongs to another
    /// feed, or the write fails.
    pub async fn update_feed_url_on_redirect(
        &self,
        feed_id: FeedId,
        new_url: &FeedUrl,
        now: UnixMillis,
    ) -> Result<(), UpdateFeedUrlError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let feed_id_str = feed_id.to_string();

        let mut dup = tx
            .query(
                "SELECT 1 FROM feeds WHERE feed_url = ?1 AND id != ?2 LIMIT 1",
                (new_url.as_str(), feed_id_str.as_str()),
            )
            .await?;
        if dup.next().await?.is_some() {
            return Err(UpdateFeedUrlError::UrlAlreadyInUse {
                new_url: new_url.as_str().to_owned(),
            });
        }
        drop(dup);

        let affected = tx
            .execute(
                "UPDATE feeds SET feed_url = ?1, updated_at = ?2 WHERE id = ?3 AND deleted_at IS NULL",
                (new_url.as_str(), now.as_millis(), feed_id_str.as_str()),
            )
            .await?;
        if affected == 0 {
            return Err(UpdateFeedUrlError::NotFound { feed_id });
        }

        tx.commit().await?;
        drop(conn);
        Ok(())
    }

    /// Lists active feeds scheduled to be polled at or before `now`.
    ///
    /// # Errors
    /// Returns [`ListFeedsError`] if querying or decoding fails.
    pub async fn list_due_feeds(
        &self,
        now: UnixMillis,
        limit: u32,
    ) -> Result<Vec<Feed>, ListFeedsError> {
        let conn = self.conn.lock().await;
        let sql = format!(
            "SELECT {} FROM feeds
             WHERE deleted_at IS NULL AND next_poll_at <= ?1
             ORDER BY next_poll_at ASC
             LIMIT ?2",
            rows::FEED_COLUMNS
        );
        let mut results = conn
            .query(&sql, (now.as_millis(), i64::from(limit)))
            .await?;
        drop(conn);
        let mut feeds = Vec::new();
        while let Some(row) = results.next().await? {
            feeds.push(rows::decode_feed(&row)?);
        }
        Ok(feeds)
    }

    /// Updates a feed's discovered title and homepage URL after a successful feed parse.
    ///
    /// Never overwrites `custom_title`, preserving any user-configured display override.
    /// Preserves an existing `site_url` when the feed temporarily omits a homepage link.
    ///
    /// # Errors
    /// Returns [`RecordPollError`] if the feed is missing or the update fails.
    pub async fn update_feed_metadata(
        &self,
        feed_id: FeedId,
        title: &FeedTitle,
        site_url: Option<&ArticleUrl>,
        now: UnixMillis,
    ) -> Result<(), RecordPollError> {
        let conn = self.conn.lock().await;
        let site_url_val = opt_text_param(site_url.map(AsRef::as_ref));
        let affected = conn
            .execute(
                "UPDATE feeds
                 SET title = ?1,
                     site_url = COALESCE(?2, site_url),
                     updated_at = ?3
                 WHERE id = ?4 AND deleted_at IS NULL",
                (
                    title.as_str(),
                    site_url_val,
                    now.as_millis(),
                    feed_id.to_string(),
                ),
            )
            .await?;
        drop(conn);
        if affected == 0 {
            return Err(RecordPollError::NotFound { feed_id });
        }
        Ok(())
    }

    /// Records a successful HTTP 200 poll, resetting failure counters and updating validators.
    ///
    /// # Errors
    /// Returns [`RecordPollError`] if the feed is missing or the update fails.
    pub async fn record_poll_success(
        &self,
        feed_id: FeedId,
        poll: &PollSuccess,
    ) -> Result<(), RecordPollError> {
        let conn = self.conn.lock().await;
        let etag = opt_text_param(poll.etag.as_deref());
        let last_modified = opt_text_param(poll.last_modified.as_deref());
        let affected = conn
            .execute(
                "UPDATE feeds
                 SET etag = ?1, last_modified = ?2, last_fetched_at = ?3,
                     last_success_at = ?3, next_poll_at = ?4,
                     consecutive_failures = 0, last_error = NULL, updated_at = ?3
                 WHERE id = ?5 AND deleted_at IS NULL",
                (
                    etag,
                    last_modified,
                    poll.fetched_at.as_millis(),
                    poll.next_poll_at.as_millis(),
                    feed_id.to_string(),
                ),
            )
            .await?;
        drop(conn);
        if affected == 0 {
            return Err(RecordPollError::NotFound { feed_id });
        }
        Ok(())
    }

    /// Records an HTTP `304 Not Modified` poll, preserving existing validators when omitted.
    ///
    /// # Errors
    /// Returns [`RecordPollError`] if the feed is missing or the update fails.
    pub async fn record_poll_not_modified(
        &self,
        feed_id: FeedId,
        poll: &PollSuccess,
    ) -> Result<(), RecordPollError> {
        let conn = self.conn.lock().await;
        let etag = opt_text_param(poll.etag.as_deref());
        let last_modified = opt_text_param(poll.last_modified.as_deref());
        let affected = conn
            .execute(
                "UPDATE feeds
                 SET etag = COALESCE(?1, etag),
                     last_modified = COALESCE(?2, last_modified),
                     last_fetched_at = ?3, last_success_at = ?3,
                     next_poll_at = ?4, consecutive_failures = 0,
                     last_error = NULL, updated_at = ?3
                 WHERE id = ?5 AND deleted_at IS NULL",
                (
                    etag,
                    last_modified,
                    poll.fetched_at.as_millis(),
                    poll.next_poll_at.as_millis(),
                    feed_id.to_string(),
                ),
            )
            .await?;
        drop(conn);
        if affected == 0 {
            return Err(RecordPollError::NotFound { feed_id });
        }
        Ok(())
    }

    /// Records a failed poll attempt, incrementing `consecutive_failures` and scheduling backoff.
    ///
    /// # Errors
    /// Returns [`RecordPollError`] if the feed is missing or the update fails.
    pub async fn record_poll_failure(
        &self,
        feed_id: FeedId,
        error_message: &str,
        fetched_at: UnixMillis,
        next_poll_at: UnixMillis,
    ) -> Result<(), RecordPollError> {
        let conn = self.conn.lock().await;
        let affected = conn
            .execute(
                "UPDATE feeds
                 SET last_fetched_at = ?1, next_poll_at = ?2,
                     consecutive_failures = consecutive_failures + 1,
                     last_error = ?3, updated_at = ?1
                 WHERE id = ?4 AND deleted_at IS NULL",
                (
                    fetched_at.as_millis(),
                    next_poll_at.as_millis(),
                    error_message,
                    feed_id.to_string(),
                ),
            )
            .await?;
        drop(conn);
        if affected == 0 {
            return Err(RecordPollError::NotFound { feed_id });
        }
        Ok(())
    }
}

async fn folder_exists(
    tx: &turso::transaction::Transaction<'_>,
    folder_id: FolderId,
) -> Result<bool, turso::Error> {
    let mut folder_rows = tx
        .query(
            "SELECT 1 FROM folders WHERE id = ?1 AND deleted_at IS NULL LIMIT 1",
            [folder_id.to_string()],
        )
        .await?;
    Ok(folder_rows.next().await?.is_some())
}

async fn insert_or_reactivate_feed(
    tx: &turso::transaction::Transaction<'_>,
    new_feed: &NewFeed,
    now: UnixMillis,
) -> Result<String, SubscribeFeedError> {
    let feed_url_str = new_feed.feed_url.as_str();
    let mut existing = tx
        .query(
            "SELECT id, deleted_at FROM feeds WHERE feed_url = ?1 LIMIT 1",
            [feed_url_str],
        )
        .await?;
    let existing_state = existing
        .next()
        .await?
        .map(|row| {
            Ok::<_, RowDecodeError>((
                rows::text(&row, 0, "feeds.id")?,
                rows::opt_integer(&row, 1, "feeds.deleted_at")?,
            ))
        })
        .transpose()?;
    drop(existing);

    let now_ms = now.as_millis();
    let site_url_val = opt_text_param(new_feed.site_url.as_ref().map(AsRef::as_ref));
    let folder_id_val = new_feed
        .folder_id
        .map_or(Value::Null, |id| Value::Text(id.to_string()));
    let fetch_full_text_val = i64::from(new_feed.fetch_full_text);

    match existing_state {
        Some((_, None)) => Err(SubscribeFeedError::AlreadySubscribed {
            feed_url: feed_url_str.to_owned(),
        }),
        Some((id, Some(_))) => {
            tx.execute(
                "UPDATE feeds
                 SET site_url = ?1, title = ?2, custom_title = NULL, folder_id = ?3,
                     fetch_full_text = ?4, next_poll_at = ?5, consecutive_failures = 0,
                     last_error = NULL, updated_at = ?5, deleted_at = NULL
                 WHERE id = ?6",
                (
                    site_url_val,
                    new_feed.title.as_str(),
                    folder_id_val,
                    fetch_full_text_val,
                    now_ms,
                    id.as_str(),
                ),
            )
            .await?;
            Ok(id)
        }
        None => {
            let id = FeedId::new().to_string();
            tx.execute(
                "INSERT INTO feeds (
                    id, feed_url, site_url, title, custom_title, folder_id,
                    fetch_full_text, next_poll_at, consecutive_failures,
                    created_at, updated_at, deleted_at
                ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, 0, ?7, ?7, NULL)",
                (
                    id.as_str(),
                    feed_url_str,
                    site_url_val,
                    new_feed.title.as_str(),
                    folder_id_val,
                    fetch_full_text_val,
                    now_ms,
                ),
            )
            .await?;
            Ok(id)
        }
    }
}
