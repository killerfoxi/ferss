//! Entry ingestion, stream queries, read-state mutations, full-text search, and retention pruning.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use thiserror::Error;
use turso::transaction::TransactionBehavior;
use turso::{Connection, Value, params_from_iter};

use crate::domain::{
    EntryId, EntryUid, FeedId, FilterState, NewEntry, PruneStats, ReadFilter, RetentionPolicy,
    SanitizedHtml, SearchHit, SearchQuery, SortOrder, StreamEntry, StreamQuery, StreamScope,
    SyncEntityType, SyncOp, TriageDecision, TriageEntryCandidate, UnixMillis,
};
use crate::search::{
    DeleteEntriesError, IndexEntriesError, OwnedSearchDocument, QuerySearchIndexError,
};

use super::{
    AppendSyncEventError, RowDecodeError, Store, append_sync_event, opt_text_param,
    read_meta_millis, rows,
};

const SECS_PER_DAY: u64 = 86_400;
const SEARCH_MIN_BATCH: usize = 200;

/// Error returned when checking which entry UIDs have already been seen or ingested.
#[derive(Debug, Error)]
pub enum FilterSeenEntriesError {
    /// Database query failed.
    #[error("failed to check existing entry UIDs")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
}

/// Error returned when ingesting feed entries fails.
#[derive(Debug, Error)]
pub enum IngestEntriesError {
    /// Database transaction failed.
    #[error("failed to ingest entries")]
    Database(#[from] turso::Error),
    /// Failed to record a triage sync event for a classified entry.
    #[error("failed to record entry triage sync event")]
    SyncEvent(#[source] AppendSyncEventError),
    /// Tantivy indexing failed after commit.
    #[error(transparent)]
    SearchIndex(#[from] IndexEntriesError),
}

/// Error returned when querying entries or fetching a single entry fails.
#[derive(Debug, Error)]
pub enum QueryStreamError {
    /// Database query failed.
    #[error("failed to query entries")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
}

/// Error returned when toggling read/unread state on one or more entries fails.
#[derive(Debug, Error)]
pub enum SetEntriesReadError {
    /// Database transaction failed.
    #[error("failed to update entry read state")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
    /// Failed to record a read-state sync event.
    #[error("failed to record entry read-state sync event")]
    SyncEvent(#[source] AppendSyncEventError),
}

/// Error returned when marking all entries in a scope read fails.
#[derive(Debug, Error)]
pub enum MarkAllReadError {
    /// Database transaction failed.
    #[error("failed to mark entries read")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
    /// Failed to record the `mark_all_read_before` sync event.
    #[error("failed to record mark_all_read_before sync event")]
    SyncEvent(#[source] AppendSyncEventError),
}

/// Error returned when saving extracted full-article text fails.
#[derive(Debug, Error)]
pub enum SaveFullTextError {
    /// No entry matched the given ID.
    #[error("entry {entry_id} not found")]
    NotFound {
        /// Missing entry ID.
        entry_id: EntryId,
    },
    /// Database operation failed.
    #[error("failed to save extracted full text")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
    /// Tantivy re-indexing failed after commit.
    #[error(transparent)]
    SearchIndex(#[from] IndexEntriesError),
}

/// Error returned when pruning old read entries fails.
#[derive(Debug, Error)]
pub enum PruneError {
    /// Database transaction failed.
    #[error("failed to prune read entries")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
    /// Tantivy deletion failed after commit.
    #[error(transparent)]
    SearchIndex(#[from] DeleteEntriesError),
}

/// Error returned when executing a full-text search across stored entries fails.
#[derive(Debug, Error)]
pub enum SearchEntriesError {
    /// Database query failed.
    #[error("failed to load search candidates from database")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
    /// Tantivy search failed.
    #[error(transparent)]
    SearchIndex(#[from] QuerySearchIndexError),
}

impl Store {
    /// Returns the subset of `uids` that already exist in `entries` or `seen_entry_uids`.
    ///
    /// Used before triage classification so feed refreshes never run semantic ML inference on
    /// duplicate or previously pruned items.
    ///
    /// # Errors
    /// Returns [`FilterSeenEntriesError`] if querying or decoding entry UIDs fails.
    pub async fn filter_seen_entry_uids(
        &self,
        uids: &[EntryUid],
    ) -> Result<HashSet<EntryUid>, FilterSeenEntriesError> {
        if uids.is_empty() {
            return Ok(HashSet::new());
        }

        let conn = self.conn.lock().await;
        let mut seen = HashSet::new();
        for chunk in uids.chunks(100) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(", ");
            let entries_sql =
                format!("SELECT entry_uid FROM entries WHERE entry_uid IN ({placeholders})");
            let tombstone_sql = format!(
                "SELECT entry_uid FROM seen_entry_uids WHERE entry_uid IN ({placeholders})"
            );
            let params: Vec<Value> = chunk
                .iter()
                .map(|uid| Value::Text(uid.as_str().to_owned()))
                .collect();

            for (sql, query_params) in [(&entries_sql, params.clone()), (&tombstone_sql, params)] {
                let mut rows = conn.query(sql, params_from_iter(query_params)).await?;
                while let Some(row) = rows.next().await? {
                    let raw = rows::text(&row, 0, "entry_uid")?;
                    let parsed = raw.parse::<EntryUid>().map_err(|source| {
                        RowDecodeError::InvalidEntryUid {
                            column: "entry_uid",
                            source,
                        }
                    })?;
                    seen.insert(parsed);
                }
            }
        }
        drop(conn);
        Ok(seen)
    }

    /// Inserts new entries while skipping any `entry_uid` already present in `entries` or
    /// `seen_entry_uids`, and indexes newly inserted entries in Tantivy.
    ///
    /// Returns the IDs of newly inserted entries.
    ///
    /// # Errors
    /// Returns [`IngestEntriesError`] if the database transaction or Tantivy indexing fails.
    pub async fn ingest_entries(
        &self,
        entries: &[NewEntry],
    ) -> Result<Vec<EntryId>, IngestEntriesError> {
        let with_defaults: Vec<(NewEntry, TriageDecision)> = entries
            .iter()
            .cloned()
            .map(|entry| (entry, TriageDecision::normal()))
            .collect();
        self.ingest_triaged_entries(&with_defaults).await
    }

    /// Inserts new entries alongside their classification decisions, auto-marking muted entries
    /// as read, skipping duplicates, and indexing newly inserted entries in Tantivy.
    ///
    /// Returns the IDs of newly inserted entries.
    ///
    /// # Errors
    /// Returns [`IngestEntriesError`] if the database transaction, sync event write, or Tantivy
    /// indexing fails.
    pub async fn ingest_triaged_entries(
        &self,
        entries: &[(NewEntry, TriageDecision)],
    ) -> Result<Vec<EntryId>, IngestEntriesError> {
        if entries.is_empty() {
            return Ok(Vec::new());
        }

        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let mut inserted_ids = Vec::new();
        let mut docs_to_index = Vec::new();

        for (entry, decision) in entries {
            let uid = entry.entry_uid.as_str();
            let mut exists = tx
                .query(
                    "SELECT 1 FROM entries WHERE entry_uid = ?1
                     UNION ALL
                     SELECT 1 FROM seen_entry_uids WHERE entry_uid = ?1
                     LIMIT 1",
                    [uid],
                )
                .await?;
            let already_seen = exists.next().await?.is_some();
            drop(exists);
            if already_seen {
                continue;
            }

            let entry_id = EntryId::new();
            insert_entry_row(&tx, entry_id, entry, decision).await?;

            if decision.filter_state != FilterState::Normal || decision.relevance_score.is_some() {
                let hlc = self.next_hlc(entry.fetched_at);
                let op = SyncOp::UpdateEntryTriage {
                    entry_uid: entry.entry_uid.clone(),
                    filter_state: decision.filter_state,
                    relevance_score: decision.relevance_score,
                    filter_reason: decision.filter_reason.clone(),
                };
                append_sync_event(
                    &tx,
                    self.device_id,
                    &hlc,
                    SyncEntityType::EntryState,
                    uid,
                    &op,
                )
                .await
                .map_err(IngestEntriesError::SyncEvent)?;
            }

            inserted_ids.push(entry_id);
            docs_to_index.push(OwnedSearchDocument {
                entry_id,
                feed_id: entry.feed_id,
                title: entry.title.clone(),
                plain_text: entry.plain_text.clone(),
                author: entry.author.clone(),
            });
        }

        tx.commit().await?;
        drop(conn);

        if !docs_to_index.is_empty() {
            self.search.upsert_owned_async(docs_to_index).await?;
        }

        Ok(inserted_ids)
    }

    /// Loads lightweight entry projections from active feeds (optionally filtered to one feed)
    /// for triage rule re-evaluation without fetching HTML body columns.
    ///
    /// # Errors
    /// Returns [`QueryStreamError`] if querying or decoding fails.
    pub async fn recent_entries_for_triage(
        &self,
        feed_id: Option<FeedId>,
        limit: u32,
    ) -> Result<Vec<TriageEntryCandidate>, QueryStreamError> {
        let conn = self.conn.lock().await;
        let (feed_clause, params) = feed_id.map_or_else(
            || ("", vec![Value::Integer(i64::from(limit))]),
            |fid| {
                (
                    "AND e.feed_id = ?",
                    vec![
                        Value::Text(fid.to_string()),
                        Value::Integer(i64::from(limit)),
                    ],
                )
            },
        );
        let sql = format!(
            "SELECT e.id, e.feed_id, e.title, e.plain_text, e.author, e.filter_state
             FROM entries e
             JOIN feeds f ON f.id = e.feed_id
             WHERE f.deleted_at IS NULL {feed_clause}
             ORDER BY e.published_at DESC, e.fetched_at DESC, e.id DESC
             LIMIT ?"
        );
        let mut results = conn.query(&sql, params_from_iter(params)).await?;
        drop(conn);
        let mut entries = Vec::new();
        while let Some(row) = results.next().await? {
            let filter_state = rows::text(&row, 5, "entries.filter_state")?
                .parse::<FilterState>()
                .map_err(RowDecodeError::from)?;
            entries.push(TriageEntryCandidate {
                id: rows::parse_id::<EntryId>(&row, 0, "entries.id")?,
                feed_id: rows::parse_id::<FeedId>(&row, 1, "entries.feed_id")?,
                title: rows::text(&row, 2, "entries.title")?,
                plain_text: rows::text(&row, 3, "entries.plain_text")?,
                author: rows::opt_text(&row, 4, "entries.author")?,
                filter_state,
            });
        }
        Ok(entries)
    }

    /// Fetches a single entry hydrated with parent feed metadata and session `is_new` status.
    ///
    /// # Errors
    /// Returns [`QueryStreamError`] if querying or decoding fails.
    pub async fn entry(&self, entry_id: EntryId) -> Result<Option<StreamEntry>, QueryStreamError> {
        let conn = self.conn.lock().await;
        let last_visit_at = read_meta_millis(&conn, "last_visit_at").await?;
        let sql = format!(
            "SELECT {} FROM entries e
             JOIN feeds f ON f.id = e.feed_id
             WHERE e.id = ?1 AND f.deleted_at IS NULL
             LIMIT 1",
            rows::STREAM_ENTRY_COLUMNS
        );
        let mut results = conn.query(&sql, [entry_id.to_string()]).await?;
        drop(conn);
        results
            .next()
            .await?
            .map(|row| rows::decode_stream_entry(&row, last_visit_at).map_err(Into::into))
            .transpose()
    }

    /// Queries a paginated stream of entries matching `query`.
    ///
    /// # Errors
    /// Returns [`QueryStreamError`] if querying or decoding fails.
    pub async fn query_stream(
        &self,
        query: StreamQuery,
    ) -> Result<Vec<StreamEntry>, QueryStreamError> {
        let conn = self.conn.lock().await;
        let last_visit_at = read_meta_millis(&conn, "last_visit_at").await?;

        let mut conditions = vec!["f.deleted_at IS NULL"];
        let mut params = Vec::new();
        match query.scope {
            StreamScope::All => {}
            StreamScope::Folder(folder_id) => {
                conditions.push("f.folder_id = ?");
                params.push(Value::Text(folder_id.to_string()));
            }
            StreamScope::Feed(feed_id) => {
                conditions.push("e.feed_id = ?");
                params.push(Value::Text(feed_id.to_string()));
            }
            StreamScope::Filtered => {
                conditions.push("e.filter_state = 'muted'");
            }
        }
        if matches!(query.read_filter, ReadFilter::UnreadOnly)
            && !matches!(query.scope, StreamScope::Filtered)
        {
            conditions.push("e.is_read = 0");
        }

        let order_sql = match query.sort {
            SortOrder::NewestFirst => "e.published_at DESC, e.fetched_at DESC, e.id DESC",
            SortOrder::OldestFirst => "e.published_at ASC, e.fetched_at ASC, e.id ASC",
        };
        params.push(Value::Integer(i64::from(query.limit)));
        params.push(Value::Integer(i64::from(query.offset)));

        let sql = format!(
            "SELECT {} FROM entries e
             JOIN feeds f ON f.id = e.feed_id
             WHERE {}
             ORDER BY {order_sql}
             LIMIT ? OFFSET ?",
            rows::STREAM_ENTRY_COLUMNS,
            conditions.join(" AND ")
        );

        let mut results = conn.query(&sql, params_from_iter(params)).await?;
        drop(conn);
        let mut entries = Vec::new();
        while let Some(row) = results.next().await? {
            entries.push(rows::decode_stream_entry(&row, last_visit_at)?);
        }
        Ok(entries)
    }

    /// Sets the read/unread state of a single entry and appends a sync event if the state changed.
    ///
    /// # Errors
    /// Returns [`SetEntriesReadError`] if the database transaction or sync event write fails.
    pub async fn set_entry_read(
        &self,
        entry_id: EntryId,
        is_read: bool,
        now: UnixMillis,
    ) -> Result<(), SetEntriesReadError> {
        self.set_entries_read(&[entry_id], is_read, now).await
    }

    /// Updates read/unread state for a batch of entries and emits sync events only for entries
    /// whose state actually transitioned.
    ///
    /// # Errors
    /// Returns [`SetEntriesReadError`] if the database transaction or sync event write fails.
    pub async fn set_entries_read(
        &self,
        entry_ids: &[EntryId],
        is_read: bool,
        now: UnixMillis,
    ) -> Result<(), SetEntriesReadError> {
        if entry_ids.is_empty() {
            return Ok(());
        }

        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let target_flag = i64::from(is_read);
        let now_ms = now.as_millis();

        for entry_id in entry_ids {
            let entry_id_str = entry_id.to_string();
            let mut existing = tx
                .query(
                    "SELECT entry_uid, is_read FROM entries WHERE id = ?1 LIMIT 1",
                    [entry_id_str.as_str()],
                )
                .await?;
            let Some(row) = existing.next().await? else {
                continue;
            };
            let uid_str = rows::text(&row, 0, "entries.entry_uid")?;
            let was_read = rows::flag(&row, 1, "entries.is_read")?;
            drop(existing);

            if was_read == is_read {
                continue;
            }

            let entry_uid: EntryUid =
                uid_str
                    .parse()
                    .map_err(|source| RowDecodeError::InvalidEntryUid {
                        column: "entries.entry_uid",
                        source,
                    })?;

            let read_at_val = if is_read {
                Value::Integer(now_ms)
            } else {
                Value::Null
            };
            tx.execute(
                "UPDATE entries SET is_read = ?1, read_at = ?2, updated_at = ?3 WHERE id = ?4",
                (target_flag, read_at_val, now_ms, entry_id_str.as_str()),
            )
            .await?;

            let hlc = self.next_hlc(now);
            let op = if is_read {
                SyncOp::MarkRead {
                    entry_uid,
                    read_at: now,
                }
            } else {
                SyncOp::MarkUnread { entry_uid }
            };
            append_sync_event(
                &tx,
                self.device_id,
                &hlc,
                SyncEntityType::EntryState,
                &uid_str,
                &op,
            )
            .await
            .map_err(SetEntriesReadError::SyncEvent)?;
        }

        tx.commit().await?;
        drop(conn);
        Ok(())
    }

    /// Marks all unread entries within `scope` fetched at or before `fetched_at_lte` as read,
    /// returning the affected [`EntryId`]s for Undo support.
    ///
    /// # Errors
    /// Returns [`MarkAllReadError`] if the database transaction or sync event write fails.
    pub async fn mark_all_read(
        &self,
        scope: StreamScope,
        fetched_at_lte: UnixMillis,
        now: UnixMillis,
    ) -> Result<Vec<EntryId>, MarkAllReadError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let (scope_condition, scope_param, scope_key) = match scope {
            StreamScope::All => (None, None, "all".to_owned()),
            StreamScope::Folder(folder_id) => (
                Some("f.folder_id = ?"),
                Some(Value::Text(folder_id.to_string())),
                format!("folder:{folder_id}"),
            ),
            StreamScope::Feed(feed_id) => {
                let mut url_rows = tx
                    .query(
                        "SELECT feed_url FROM feeds WHERE id = ?1 LIMIT 1",
                        [feed_id.to_string()],
                    )
                    .await?;
                let feed_key = match url_rows.next().await? {
                    Some(row) => format!("feed:{}", rows::text(&row, 0, "feeds.feed_url")?),
                    None => format!("feed:{feed_id}"),
                };
                (
                    Some("e.feed_id = ?"),
                    Some(Value::Text(feed_id.to_string())),
                    feed_key,
                )
            }
            StreamScope::Filtered => (
                Some("e.filter_state = 'muted'"),
                None,
                "filtered".to_owned(),
            ),
        };

        let mut conditions = vec!["f.deleted_at IS NULL", "e.is_read = 0", "e.fetched_at <= ?"];
        let mut params = vec![Value::Integer(fetched_at_lte.as_millis())];
        if let Some(cond) = scope_condition {
            conditions.push(cond);
        }
        if let Some(param) = scope_param {
            params.push(param);
        }

        let select_sql = format!(
            "SELECT e.id FROM entries e
             JOIN feeds f ON f.id = e.feed_id
             WHERE {}",
            conditions.join(" AND ")
        );
        let mut id_rows = tx.query(&select_sql, params_from_iter(params)).await?;
        let mut affected = Vec::new();
        while let Some(row) = id_rows.next().await? {
            affected.push(rows::parse_id::<EntryId>(&row, 0, "entries.id")?);
        }
        drop(id_rows);

        if affected.is_empty() {
            return Ok(Vec::new());
        }

        let now_ms = now.as_millis();
        for chunk in affected.chunks(100) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "UPDATE entries SET is_read = 1, read_at = ?, updated_at = ? WHERE id IN ({placeholders})"
            );
            let mut update_params = Vec::with_capacity(chunk.len() + 2);
            update_params.push(Value::Integer(now_ms));
            update_params.push(Value::Integer(now_ms));
            update_params.extend(chunk.iter().map(|id| Value::Text(id.to_string())));
            tx.execute(&sql, params_from_iter(update_params)).await?;
        }

        let hlc = self.next_hlc(now);
        let op = SyncOp::MarkAllReadBefore {
            scope: scope_key.clone(),
            fetched_at_lte,
            read_at: now,
        };
        append_sync_event(
            &tx,
            self.device_id,
            &hlc,
            SyncEntityType::EntryState,
            &scope_key,
            &op,
        )
        .await
        .map_err(MarkAllReadError::SyncEvent)?;

        tx.commit().await?;
        drop(conn);
        Ok(affected)
    }

    /// Saves Readability-extracted full-article HTML and refreshes the entry in Tantivy.
    ///
    /// # Errors
    /// Returns [`SaveFullTextError`] if the entry does not exist, the database update fails, or
    /// Tantivy re-indexing fails.
    pub async fn save_full_text(
        &self,
        entry_id: EntryId,
        full_text_html: &SanitizedHtml,
        plain_text: &str,
        now: UnixMillis,
    ) -> Result<(), SaveFullTextError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let entry_id_str = entry_id.to_string();

        let mut existing = tx
            .query(
                "SELECT feed_id, title, author FROM entries WHERE id = ?1 LIMIT 1",
                [entry_id_str.as_str()],
            )
            .await?;
        let Some(row) = existing.next().await? else {
            return Err(SaveFullTextError::NotFound { entry_id });
        };
        let feed_id = rows::parse_id::<FeedId>(&row, 0, "entries.feed_id")?;
        let title = rows::text(&row, 1, "entries.title")?;
        let author = rows::opt_text(&row, 2, "entries.author")?;
        drop(existing);

        tx.execute(
            "UPDATE entries SET full_text_html = ?1, plain_text = ?2, updated_at = ?3 WHERE id = ?4",
            (
                full_text_html.as_str(),
                plain_text,
                now.as_millis(),
                entry_id_str.as_str(),
            ),
        )
        .await?;
        tx.commit().await?;
        drop(conn);

        self.search
            .upsert_owned_async(vec![OwnedSearchDocument {
                entry_id,
                feed_id,
                title,
                plain_text: plain_text.to_owned(),
                author,
            }])
            .await?;
        Ok(())
    }

    /// Prunes read entries older than `max_read_age_days` or exceeding `max_read_per_feed`,
    /// recording tombstones in `seen_entry_uids` and deleting them from Tantivy.
    ///
    /// Unread entries are strictly preserved.
    ///
    /// # Errors
    /// Returns [`PruneError`] if querying, pruning, or deleting from Tantivy fails.
    pub async fn prune_read_entries(
        &self,
        policy: RetentionPolicy,
        now: UnixMillis,
    ) -> Result<PruneStats, PruneError> {
        let age_window =
            Duration::from_secs(u64::from(policy.max_read_age_days).saturating_mul(SECS_PER_DAY));
        let cutoff = now.saturating_sub(age_window);
        let max_per_feed = usize::try_from(policy.max_read_per_feed).unwrap_or(usize::MAX);

        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let mut results = tx
            .query(
                "SELECT id, entry_uid, feed_id, published_at
                 FROM entries
                 WHERE is_read = 1
                 ORDER BY feed_id ASC, published_at DESC, fetched_at DESC, id DESC",
                (),
            )
            .await?;

        let mut seen_per_feed: HashMap<FeedId, usize> = HashMap::new();
        let mut to_prune: Vec<(EntryId, String, FeedId)> = Vec::new();
        while let Some(row) = results.next().await? {
            let entry_id = rows::parse_id::<EntryId>(&row, 0, "entries.id")?;
            let uid = rows::text(&row, 1, "entries.entry_uid")?;
            let feed_id = rows::parse_id::<FeedId>(&row, 2, "entries.feed_id")?;
            let published_at = rows::millis(&row, 3, "entries.published_at")?;

            let rank = seen_per_feed
                .entry(feed_id)
                .and_modify(|c| *c = c.saturating_add(1))
                .or_insert(1);
            let expired = published_at < cutoff;
            let over_cap = *rank > max_per_feed;
            if expired || over_cap {
                to_prune.push((entry_id, uid, feed_id));
            }
        }
        drop(results);

        if to_prune.is_empty() {
            return Ok(PruneStats::default());
        }

        let now_ms = now.as_millis();
        let mut pruned_ids = Vec::with_capacity(to_prune.len());
        for (entry_id, entry_uid, feed_id) in to_prune {
            tx.execute(
                "INSERT INTO seen_entry_uids (entry_uid, feed_id, pruned_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(entry_uid) DO NOTHING",
                (entry_uid.as_str(), feed_id.to_string(), now_ms),
            )
            .await?;
            tx.execute("DELETE FROM entries WHERE id = ?1", [entry_id.to_string()])
                .await?;
            pruned_ids.push(entry_id);
        }

        tx.commit().await?;
        drop(conn);

        let pruned_ids_len = pruned_ids.len();
        self.search.delete_entries_async(pruned_ids).await?;
        Ok(PruneStats {
            entries_pruned: u64::try_from(pruned_ids_len).unwrap_or(u64::MAX),
        })
    }

    /// Searches entries via Tantivy BM25 ranking with HTML-escaped `<mark>` highlights, scoped
    /// to active feeds matching `scope` and `read_filter`.
    ///
    /// # Errors
    /// Returns [`SearchEntriesError`] if Tantivy search or SQLite hydration fails.
    pub async fn search_entries(
        &self,
        query: &SearchQuery,
        scope: StreamScope,
        read_filter: ReadFilter,
        limit: u32,
    ) -> Result<Vec<SearchHit>, SearchEntriesError> {
        let target = usize::try_from(limit).unwrap_or(usize::MAX);
        if target == 0 {
            return Ok(Vec::new());
        }

        let (last_visit_at, feed_ids) = {
            let conn = self.conn.lock().await;
            let last_visit_at = read_meta_millis(&conn, "last_visit_at").await?;
            let feed_ids = active_feed_ids_for_scope(&conn, scope).await?;
            drop(conn);
            (last_visit_at, feed_ids)
        };
        if feed_ids.is_empty() {
            return Ok(Vec::new());
        }

        let batch_size = target.saturating_mul(4).max(SEARCH_MIN_BATCH);
        let mut offset = 0usize;
        let mut hits = Vec::with_capacity(target.min(batch_size));
        let mut seen_ids = HashSet::new();

        loop {
            let raw_hits = self
                .search
                .search_async(query.clone(), Some(feed_ids.clone()), batch_size, offset)
                .await?;
            if raw_hits.is_empty() {
                break;
            }
            let raw_len = raw_hits.len();
            let candidate_ids: Vec<EntryId> = raw_hits.iter().map(|h| h.entry_id).collect();
            let mut hydrated = {
                let conn = self.conn.lock().await;
                let res = hydrate_entries_by_id(
                    &conn,
                    &candidate_ids,
                    read_filter,
                    scope == StreamScope::Filtered,
                    last_visit_at,
                )
                .await?;
                drop(conn);
                res
            };

            for raw in raw_hits {
                if !seen_ids.insert(raw.entry_id) {
                    continue;
                }
                if let Some(entry) = hydrated.remove(&raw.entry_id) {
                    hits.push(SearchHit {
                        entry,
                        score: raw.score,
                        snippet_html: raw.snippet_html,
                    });
                    if hits.len() >= target {
                        return Ok(hits);
                    }
                }
            }

            if raw_len < batch_size {
                break;
            }
            offset = offset.saturating_add(raw_len);
        }

        Ok(hits)
    }
}

async fn insert_entry_row(
    tx: &turso::transaction::Transaction<'_>,
    entry_id: EntryId,
    entry: &NewEntry,
    decision: &TriageDecision,
) -> Result<(), turso::Error> {
    let is_muted = decision.filter_state == FilterState::Muted;
    let is_read_val = i64::from(is_muted);
    let read_at_val = if is_muted {
        Value::Integer(entry.fetched_at.as_millis())
    } else {
        Value::Null
    };
    let score_val = decision
        .relevance_score
        .map_or(Value::Null, |s| Value::Real(f64::from(s.value())));
    let reason_val = opt_text_param(decision.filter_reason.as_deref());

    tx.execute(
        "INSERT INTO entries (
            id, entry_uid, feed_id, guid, url, title, author,
            summary_html, content_html, full_text_html, plain_text,
            published_at, fetched_at, is_read, read_at, is_starred,
            filter_state, relevance_score, filter_reason, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 0, ?16, ?17, ?18, ?13)",
        params_from_iter([
            Value::Text(entry_id.to_string()),
            Value::Text(entry.entry_uid.as_str().to_owned()),
            Value::Text(entry.feed_id.to_string()),
            opt_text_param(entry.guid.as_deref()),
            opt_text_param(entry.url.as_ref().map(AsRef::as_ref)),
            Value::Text(entry.title.clone()),
            opt_text_param(entry.author.as_deref()),
            opt_text_param(entry.summary_html.as_ref().map(AsRef::as_ref)),
            opt_text_param(entry.content_html.as_ref().map(AsRef::as_ref)),
            opt_text_param(entry.full_text_html.as_ref().map(AsRef::as_ref)),
            Value::Text(entry.plain_text.clone()),
            Value::Integer(entry.published_at.as_millis()),
            Value::Integer(entry.fetched_at.as_millis()),
            Value::Integer(is_read_val),
            read_at_val,
            Value::Text(decision.filter_state.as_str().to_owned()),
            score_val,
            reason_val,
        ]),
    )
    .await?;
    Ok(())
}

async fn active_feed_ids_for_scope(
    conn: &Connection,
    scope: StreamScope,
) -> Result<Vec<FeedId>, SearchEntriesError> {
    let mut results = match scope {
        StreamScope::All | StreamScope::Filtered => {
            conn.query("SELECT id FROM feeds WHERE deleted_at IS NULL", ())
                .await?
        }
        StreamScope::Folder(folder_id) => {
            conn.query(
                "SELECT id FROM feeds WHERE deleted_at IS NULL AND folder_id = ?1",
                [folder_id.to_string()],
            )
            .await?
        }
        StreamScope::Feed(feed_id) => {
            conn.query(
                "SELECT id FROM feeds WHERE deleted_at IS NULL AND id = ?1",
                [feed_id.to_string()],
            )
            .await?
        }
    };
    let mut ids = Vec::new();
    while let Some(row) = results.next().await? {
        ids.push(rows::parse_id::<FeedId>(&row, 0, "feeds.id")?);
    }
    Ok(ids)
}

async fn hydrate_entries_by_id(
    conn: &Connection,
    entry_ids: &[EntryId],
    read_filter: ReadFilter,
    filtered_only: bool,
    last_visit_at: UnixMillis,
) -> Result<HashMap<EntryId, StreamEntry>, SearchEntriesError> {
    if entry_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let placeholders = std::iter::repeat_n("?", entry_ids.len())
        .collect::<Vec<_>>()
        .join(", ");
    let filter_clause = if filtered_only {
        " AND e.filter_state = 'muted'"
    } else if matches!(read_filter, ReadFilter::UnreadOnly) {
        " AND e.is_read = 0"
    } else {
        ""
    };
    let sql = format!(
        "SELECT {} FROM entries e
         JOIN feeds f ON f.id = e.feed_id
         WHERE f.deleted_at IS NULL AND e.id IN ({placeholders}){filter_clause}",
        rows::STREAM_ENTRY_COLUMNS
    );
    let params: Vec<Value> = entry_ids
        .iter()
        .map(|id| Value::Text(id.to_string()))
        .collect();
    let mut results = conn.query(&sql, params_from_iter(params)).await?;
    let mut entries = HashMap::with_capacity(entry_ids.len());
    while let Some(row) = results.next().await? {
        let entry = rows::decode_stream_entry(&row, last_visit_at)?;
        entries.insert(entry.id, entry);
    }
    Ok(entries)
}
