//! Admin dashboard aggregate statistics and destructive content purge operations.

use thiserror::Error;
use turso::transaction::TransactionBehavior;

use crate::domain::{ClearEntriesStats, EntryId, FeedId, PurgeFeedStats, StoreStats};
use crate::search::{ClearSearchIndexError, DeleteEntriesError};

use super::{RowDecodeError, Store, rows};

/// Error returned when computing aggregate store statistics fails.
#[derive(Debug, Error)]
pub enum StoreStatsError {
    /// Database query failed.
    #[error("failed to query store statistics")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
}

/// Error returned when permanently purging a feed and its stored content fails.
#[derive(Debug, Error)]
pub enum PurgeFeedError {
    /// No active feed matched the given ID.
    #[error("feed {feed_id} not found")]
    NotFound {
        /// Missing feed ID.
        feed_id: FeedId,
    },
    /// Database transaction failed.
    #[error("failed to purge feed")]
    Database(#[from] turso::Error),
    /// Row decoding failed while collecting entry IDs to delete from search.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
    /// Tantivy deletion failed after the database commit.
    #[error(transparent)]
    SearchIndex(#[from] DeleteEntriesError),
}

/// Error returned when clearing all stored entries from a store fails.
#[derive(Debug, Error)]
pub enum ClearEntriesError {
    /// Database transaction failed.
    #[error("failed to clear stored entries")]
    Database(#[from] turso::Error),
    /// Tantivy clear failed after the database commit.
    #[error(transparent)]
    SearchIndex(#[from] ClearSearchIndexError),
}

impl Store {
    /// Returns aggregate counts of active feeds, active folders, entries, and unread entries.
    ///
    /// # Errors
    /// Returns [`StoreStatsError`] if querying or decoding aggregate counts fails.
    pub async fn stats(&self) -> Result<StoreStats, StoreStatsError> {
        let conn = self.conn.lock().await;
        let mut results = conn
            .query(
                "SELECT
                     (SELECT COUNT(*) FROM feeds WHERE deleted_at IS NULL),
                     (SELECT COUNT(*) FROM folders WHERE deleted_at IS NULL),
                     COUNT(e.id),
                     COALESCE(SUM(CASE WHEN e.is_read = 0 THEN 1 ELSE 0 END), 0)
                 FROM entries e
                 JOIN feeds f ON f.id = e.feed_id
                 WHERE f.deleted_at IS NULL",
                (),
            )
            .await?;
        let row = results
            .next()
            .await?
            .ok_or(turso::Error::QueryReturnedNoRows)?;
        drop(results);
        drop(conn);

        Ok(StoreStats {
            feed_count: rows::unsigned(&row, 0, "feed_count")?,
            folder_count: rows::unsigned(&row, 1, "folder_count")?,
            entry_count: rows::unsigned(&row, 2, "entry_count")?,
            unread_count: rows::unsigned(&row, 3, "unread_count")?,
        })
    }

    /// Permanently removes an active feed, its entries, its `seen_entry_uids` tombstones,
    /// and its indexed Tantivy search documents.
    ///
    /// # Errors
    /// Returns [`PurgeFeedError`] if the feed is not found, the database transaction fails,
    /// or deleting documents from Tantivy fails after commit.
    pub async fn purge_feed(&self, feed_id: FeedId) -> Result<PurgeFeedStats, PurgeFeedError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let feed_id_str = feed_id.to_string();

        let mut existing = tx
            .query(
                "SELECT id FROM feeds WHERE id = ?1 AND deleted_at IS NULL LIMIT 1",
                [feed_id_str.as_str()],
            )
            .await?;
        if existing.next().await?.is_none() {
            return Err(PurgeFeedError::NotFound { feed_id });
        }
        drop(existing);

        let mut id_rows = tx
            .query(
                "SELECT id FROM entries WHERE feed_id = ?1",
                [feed_id_str.as_str()],
            )
            .await?;
        let mut deleted_ids = Vec::new();
        while let Some(row) = id_rows.next().await? {
            deleted_ids.push(rows::parse_id::<EntryId>(&row, 0, "entries.id")?);
        }
        drop(id_rows);

        let entries_removed = if deleted_ids.is_empty() {
            0
        } else {
            tx.execute(
                "DELETE FROM entries WHERE feed_id = ?1",
                [feed_id_str.as_str()],
            )
            .await?
        };
        tx.execute(
            "DELETE FROM seen_entry_uids WHERE feed_id = ?1",
            [feed_id_str.as_str()],
        )
        .await?;
        tx.execute("DELETE FROM feeds WHERE id = ?1", [feed_id_str.as_str()])
            .await?;

        tx.commit().await?;
        drop(conn);

        self.search.delete_entries_async(deleted_ids).await?;
        Ok(PurgeFeedStats { entries_removed })
    }

    /// Removes all entries and `seen_entry_uids` tombstones from this store, resets HTTP
    /// validators and `pruned_before` on active feeds, and clears the Tantivy full-text search
    /// index.
    ///
    /// Active feed subscriptions and folders are preserved.
    ///
    /// # Errors
    /// Returns [`ClearEntriesError`] if the database transaction fails or clearing the
    /// Tantivy index fails after commit.
    pub async fn clear_all_entries(&self) -> Result<ClearEntriesStats, ClearEntriesError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let entries_removed = tx.execute("DELETE FROM entries", ()).await?;
        tx.execute("DELETE FROM seen_entry_uids", ()).await?;
        tx.execute(
            "UPDATE feeds SET etag = NULL, last_modified = NULL, pruned_before = NULL WHERE deleted_at IS NULL",
            (),
        )
        .await?;

        tx.commit().await?;
        drop(conn);

        self.search.clear_all_async().await?;
        Ok(ClearEntriesStats { entries_removed })
    }
}
