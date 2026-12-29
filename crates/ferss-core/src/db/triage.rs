//! Triage rule CRUD, entry triage updates, and manual unmute persistence with sync events.

use thiserror::Error;
use turso::Value;
use turso::transaction::TransactionBehavior;

use crate::domain::{
    EntryId, EntryUid, FeedId, FilterState, NewTriageRule, SyncEntityType, SyncOp, TriageDecision,
    TriageRule, TriageRuleId, TriageRuleUpdate, UnixMillis,
};

use super::{AppendSyncEventError, RowDecodeError, Store, append_sync_event, opt_text_param, rows};

/// Error returned when creating a triage rule fails.
#[derive(Debug, Error)]
pub enum CreateTriageRuleError {
    /// Target feed does not exist or was unsubscribed.
    #[error("feed {feed_id} not found")]
    FeedNotFound {
        /// Missing feed ID.
        feed_id: FeedId,
    },
    /// Failed to serialize the rule matcher predicate.
    #[error("failed to serialize triage rule matcher")]
    SerializeMatcher(#[from] serde_json::Error),
    /// Database operation failed.
    #[error("failed to create triage rule")]
    Database(#[from] turso::Error),
    /// Failed to record the `upsert_triage_rule` sync event.
    #[error("failed to record triage rule sync event")]
    SyncEvent(#[source] AppendSyncEventError),
}

/// Error returned when updating or toggling a triage rule fails.
#[derive(Debug, Error)]
pub enum UpdateTriageRuleError {
    /// Target rule does not exist or was deleted.
    #[error("triage rule {rule_id} not found")]
    NotFound {
        /// Missing rule ID.
        rule_id: TriageRuleId,
    },
    /// Target feed does not exist or was unsubscribed.
    #[error("feed {feed_id} not found")]
    FeedNotFound {
        /// Missing feed ID.
        feed_id: FeedId,
    },
    /// Failed to serialize the rule matcher predicate.
    #[error("failed to serialize triage rule matcher")]
    SerializeMatcher(#[from] serde_json::Error),
    /// Database operation failed.
    #[error("failed to update triage rule")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
    /// Failed to record the `upsert_triage_rule` sync event.
    #[error("failed to record triage rule sync event")]
    SyncEvent(#[source] AppendSyncEventError),
}

/// Error returned when soft-deleting a triage rule fails.
#[derive(Debug, Error)]
pub enum DeleteTriageRuleError {
    /// Target rule does not exist or was already deleted.
    #[error("triage rule {rule_id} not found")]
    NotFound {
        /// Missing rule ID.
        rule_id: TriageRuleId,
    },
    /// Database operation failed.
    #[error("failed to delete triage rule")]
    Database(#[from] turso::Error),
    /// Failed to record the `delete_triage_rule` sync event.
    #[error("failed to record delete_triage_rule sync event")]
    SyncEvent(#[source] AppendSyncEventError),
}

/// Error returned when querying triage rules fails.
#[derive(Debug, Error)]
pub enum ListTriageRulesError {
    /// Database query failed.
    #[error("failed to query triage rules")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
}

/// Error returned when applying a [`TriageDecision`] to an existing entry fails.
#[derive(Debug, Error)]
pub enum UpdateEntryTriageError {
    /// Entry does not exist.
    #[error("entry {entry_id} not found")]
    NotFound {
        /// Missing entry ID.
        entry_id: EntryId,
    },
    /// Database operation failed.
    #[error("failed to update entry triage state")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
    /// Failed to record the triage sync event.
    #[error("failed to record entry triage sync event")]
    SyncEvent(#[source] AppendSyncEventError),
}

/// Error returned when unmuting an entry back to normal unread state fails.
#[derive(Debug, Error)]
pub enum UnmuteEntryError {
    /// Entry does not exist.
    #[error("entry {entry_id} not found")]
    NotFound {
        /// Missing entry ID.
        entry_id: EntryId,
    },
    /// Database operation failed.
    #[error("failed to unmute entry")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
    /// Failed to record unmute sync events.
    #[error("failed to record unmute sync event")]
    SyncEvent(#[source] AppendSyncEventError),
}

impl Store {
    /// Creates a new triage rule and appends an `upsert_triage_rule` sync event.
    ///
    /// # Errors
    /// Returns [`CreateTriageRuleError`] if the optional `feed_id` is missing, matcher
    /// serialization fails, or the database write fails.
    pub async fn create_triage_rule(
        &self,
        new_rule: NewTriageRule,
        now: UnixMillis,
    ) -> Result<TriageRule, CreateTriageRuleError> {
        let matcher_json = serde_json::to_string(&new_rule.matcher)?;
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        if let Some(feed_id) = new_rule.feed_id
            && !active_feed_exists(&tx, feed_id).await?
        {
            return Err(CreateTriageRuleError::FeedNotFound { feed_id });
        }

        let id = TriageRuleId::new();
        let now_ms = now.as_millis();
        let feed_id_val = new_rule
            .feed_id
            .map_or(Value::Null, |fid| Value::Text(fid.to_string()));
        tx.execute(
            "INSERT INTO triage_rules (
                id, feed_id, name, action, matcher_json, enabled, created_at, updated_at, deleted_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, NULL)",
            (
                id.to_string(),
                feed_id_val,
                new_rule.name.as_str(),
                new_rule.action.as_str(),
                matcher_json,
                i64::from(new_rule.enabled),
                now_ms,
            ),
        )
        .await?;

        let rule = TriageRule {
            id,
            feed_id: new_rule.feed_id,
            name: new_rule.name,
            action: new_rule.action,
            matcher: new_rule.matcher,
            enabled: new_rule.enabled,
            created_at: now,
            updated_at: now,
        };
        let hlc = self.next_hlc(now);
        let op = upsert_op(&rule);
        append_sync_event(
            &tx,
            self.device_id,
            &hlc,
            SyncEntityType::TriageRule,
            &id.to_string(),
            &op,
        )
        .await
        .map_err(CreateTriageRuleError::SyncEvent)?;

        tx.commit().await?;
        drop(conn);
        Ok(rule)
    }

    /// Updates an existing triage rule and appends an `upsert_triage_rule` sync event.
    ///
    /// # Errors
    /// Returns [`UpdateTriageRuleError`] if the rule or optional `feed_id` is missing, matcher
    /// serialization fails, or the database write fails.
    pub async fn update_triage_rule(
        &self,
        rule_id: TriageRuleId,
        update: TriageRuleUpdate,
        now: UnixMillis,
    ) -> Result<TriageRule, UpdateTriageRuleError> {
        let matcher_json = serde_json::to_string(&update.matcher)?;
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let rule_id_str = rule_id.to_string();

        let created_at = load_active_rule_created_at(&tx, &rule_id_str)
            .await?
            .ok_or(UpdateTriageRuleError::NotFound { rule_id })?;

        if let Some(feed_id) = update.feed_id
            && !active_feed_exists(&tx, feed_id).await?
        {
            return Err(UpdateTriageRuleError::FeedNotFound { feed_id });
        }

        let feed_id_val = update
            .feed_id
            .map_or(Value::Null, |fid| Value::Text(fid.to_string()));
        tx.execute(
            "UPDATE triage_rules
             SET feed_id = ?1, name = ?2, action = ?3, matcher_json = ?4, enabled = ?5, updated_at = ?6
             WHERE id = ?7 AND deleted_at IS NULL",
            (
                feed_id_val,
                update.name.as_str(),
                update.action.as_str(),
                matcher_json,
                i64::from(update.enabled),
                now.as_millis(),
                rule_id_str.as_str(),
            ),
        )
        .await?;

        let rule = TriageRule {
            id: rule_id,
            feed_id: update.feed_id,
            name: update.name,
            action: update.action,
            matcher: update.matcher,
            enabled: update.enabled,
            created_at,
            updated_at: now,
        };
        let hlc = self.next_hlc(now);
        let op = upsert_op(&rule);
        append_sync_event(
            &tx,
            self.device_id,
            &hlc,
            SyncEntityType::TriageRule,
            &rule_id_str,
            &op,
        )
        .await
        .map_err(UpdateTriageRuleError::SyncEvent)?;

        tx.commit().await?;
        drop(conn);
        Ok(rule)
    }

    /// Enables or disables an existing triage rule and appends an `upsert_triage_rule` sync event.
    ///
    /// # Errors
    /// Returns [`UpdateTriageRuleError`] if the rule is missing or the database write fails.
    pub async fn set_triage_rule_enabled(
        &self,
        rule_id: TriageRuleId,
        enabled: bool,
        now: UnixMillis,
    ) -> Result<TriageRule, UpdateTriageRuleError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let rule_id_str = rule_id.to_string();

        let sql = format!(
            "SELECT {} FROM triage_rules WHERE id = ?1 AND deleted_at IS NULL LIMIT 1",
            rows::TRIAGE_RULE_COLUMNS
        );
        let mut existing = tx.query(&sql, [rule_id_str.as_str()]).await?;
        let Some(row) = existing.next().await? else {
            return Err(UpdateTriageRuleError::NotFound { rule_id });
        };
        let mut rule = rows::decode_triage_rule(&row)?;
        drop(existing);

        tx.execute(
            "UPDATE triage_rules SET enabled = ?1, updated_at = ?2 WHERE id = ?3 AND deleted_at IS NULL",
            (i64::from(enabled), now.as_millis(), rule_id_str.as_str()),
        )
        .await?;

        rule.enabled = enabled;
        rule.updated_at = now;
        let hlc = self.next_hlc(now);
        let op = upsert_op(&rule);
        append_sync_event(
            &tx,
            self.device_id,
            &hlc,
            SyncEntityType::TriageRule,
            &rule_id_str,
            &op,
        )
        .await
        .map_err(UpdateTriageRuleError::SyncEvent)?;

        tx.commit().await?;
        drop(conn);
        Ok(rule)
    }

    /// Soft-deletes a triage rule and appends a `delete_triage_rule` sync event.
    ///
    /// # Errors
    /// Returns [`DeleteTriageRuleError`] if the rule is missing or the database write fails.
    pub async fn delete_triage_rule(
        &self,
        rule_id: TriageRuleId,
        now: UnixMillis,
    ) -> Result<(), DeleteTriageRuleError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let rule_id_str = rule_id.to_string();
        let now_ms = now.as_millis();

        let affected = tx
            .execute(
                "UPDATE triage_rules SET deleted_at = ?1, updated_at = ?1 WHERE id = ?2 AND deleted_at IS NULL",
                (now_ms, rule_id_str.as_str()),
            )
            .await?;
        if affected == 0 {
            return Err(DeleteTriageRuleError::NotFound { rule_id });
        }

        let hlc = self.next_hlc(now);
        append_sync_event(
            &tx,
            self.device_id,
            &hlc,
            SyncEntityType::TriageRule,
            &rule_id_str,
            &SyncOp::DeleteTriageRule,
        )
        .await
        .map_err(DeleteTriageRuleError::SyncEvent)?;

        tx.commit().await?;
        drop(conn);
        Ok(())
    }

    /// Lists all active triage rules ordered by creation timestamp ascending.
    ///
    /// # Errors
    /// Returns [`ListTriageRulesError`] if querying or decoding fails.
    pub async fn list_triage_rules(&self) -> Result<Vec<TriageRule>, ListTriageRulesError> {
        let conn = self.conn.lock().await;
        let sql = format!(
            "SELECT {} FROM triage_rules WHERE deleted_at IS NULL ORDER BY created_at ASC, id ASC",
            rows::TRIAGE_RULE_COLUMNS
        );
        let mut results = conn.query(&sql, ()).await?;
        drop(conn);
        let mut rules = Vec::new();
        while let Some(row) = results.next().await? {
            rules.push(rows::decode_triage_rule(&row)?);
        }
        Ok(rules)
    }

    /// Fetches a single active triage rule by ID.
    ///
    /// # Errors
    /// Returns [`ListTriageRulesError`] if querying or decoding fails.
    pub async fn triage_rule(
        &self,
        rule_id: TriageRuleId,
    ) -> Result<Option<TriageRule>, ListTriageRulesError> {
        let conn = self.conn.lock().await;
        let sql = format!(
            "SELECT {} FROM triage_rules WHERE id = ?1 AND deleted_at IS NULL LIMIT 1",
            rows::TRIAGE_RULE_COLUMNS
        );
        let mut results = conn.query(&sql, [rule_id.to_string()]).await?;
        drop(conn);
        results
            .next()
            .await?
            .map(|row| rows::decode_triage_rule(&row).map_err(Into::into))
            .transpose()
    }

    /// Applies a [`TriageDecision`] to an existing entry, auto-marking muted entries read.
    ///
    /// Emits `UpdateEntryTriage` (and `MarkRead` when muting an unread entry) only when the
    /// persisted state actually changes.
    ///
    /// # Errors
    /// Returns [`UpdateEntryTriageError`] if the entry is missing, decoding fails, or the write
    /// fails.
    pub async fn apply_entry_triage(
        &self,
        entry_id: EntryId,
        decision: &TriageDecision,
        now: UnixMillis,
    ) -> Result<(), UpdateEntryTriageError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let entry_id_str = entry_id.to_string();

        let mut existing = tx
            .query(
                "SELECT entry_uid, is_read, filter_state, relevance_score, filter_reason
                 FROM entries WHERE id = ?1 LIMIT 1",
                [entry_id_str.as_str()],
            )
            .await?;
        let Some(row) = existing.next().await? else {
            return Err(UpdateEntryTriageError::NotFound { entry_id });
        };
        let uid_str = rows::text(&row, 0, "entries.entry_uid")?;
        let was_read = rows::flag(&row, 1, "entries.is_read")?;
        let prev_state = rows::text(&row, 2, "entries.filter_state")?
            .parse::<FilterState>()
            .map_err(RowDecodeError::from)?;
        let prev_score = rows::opt_confidence(&row, 3, "entries.relevance_score")?;
        let prev_reason = rows::opt_text(&row, 4, "entries.filter_reason")?;
        drop(existing);

        let unchanged = prev_state == decision.filter_state
            && prev_score == decision.relevance_score
            && prev_reason == decision.filter_reason
            && (decision.filter_state != FilterState::Muted || was_read);
        if unchanged {
            return Ok(());
        }

        let canonical_uid: EntryUid =
            uid_str
                .parse()
                .map_err(|source| RowDecodeError::InvalidEntryUid {
                    column: "entries.entry_uid",
                    source,
                })?;

        write_entry_triage_row(&tx, &entry_id_str, decision, now.as_millis()).await?;

        if decision.filter_state == FilterState::Muted && !was_read {
            let hlc = self.next_hlc(now);
            let read_op = SyncOp::MarkRead {
                entry_uid: canonical_uid.clone(),
                read_at: now,
            };
            append_sync_event(
                &tx,
                self.device_id,
                &hlc,
                SyncEntityType::EntryState,
                &uid_str,
                &read_op,
            )
            .await
            .map_err(UpdateEntryTriageError::SyncEvent)?;
        }

        let hlc = self.next_hlc(now);
        let triage_op = SyncOp::UpdateEntryTriage {
            entry_uid: canonical_uid,
            filter_state: decision.filter_state,
            relevance_score: decision.relevance_score,
            filter_reason: decision.filter_reason.clone(),
        };
        append_sync_event(
            &tx,
            self.device_id,
            &hlc,
            SyncEntityType::EntryState,
            &uid_str,
            &triage_op,
        )
        .await
        .map_err(UpdateEntryTriageError::SyncEvent)?;

        tx.commit().await?;
        drop(conn);
        Ok(())
    }

    /// Restores a muted entry to `Normal` and unread state, emitting `MarkUnread` and
    /// `UpdateEntryTriage` sync events in the same transaction when the state changes.
    ///
    /// # Errors
    /// Returns [`UnmuteEntryError`] if the entry is missing, decoding fails, or the database write
    /// fails.
    pub async fn unmute_entry(
        &self,
        entry_id: EntryId,
        now: UnixMillis,
    ) -> Result<(), UnmuteEntryError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let entry_id_str = entry_id.to_string();

        let mut existing = tx
            .query(
                "SELECT entry_uid, is_read, filter_state FROM entries WHERE id = ?1 LIMIT 1",
                [entry_id_str.as_str()],
            )
            .await?;
        let Some(row) = existing.next().await? else {
            return Err(UnmuteEntryError::NotFound { entry_id });
        };
        let uid_str = rows::text(&row, 0, "entries.entry_uid")?;
        let was_read = rows::flag(&row, 1, "entries.is_read")?;
        let prev_state = rows::text(&row, 2, "entries.filter_state")?
            .parse::<FilterState>()
            .map_err(RowDecodeError::from)?;
        drop(existing);

        if prev_state == FilterState::Normal && !was_read {
            return Ok(());
        }

        let canonical_uid: EntryUid =
            uid_str
                .parse()
                .map_err(|source| RowDecodeError::InvalidEntryUid {
                    column: "entries.entry_uid",
                    source,
                })?;

        tx.execute(
            "UPDATE entries
             SET filter_state = 'normal', relevance_score = NULL, filter_reason = NULL,
                 is_read = 0, read_at = NULL, updated_at = ?1
             WHERE id = ?2",
            (now.as_millis(), entry_id_str.as_str()),
        )
        .await?;

        let read_hlc = self.next_hlc(now);
        let read_op = SyncOp::MarkUnread {
            entry_uid: canonical_uid.clone(),
        };
        append_sync_event(
            &tx,
            self.device_id,
            &read_hlc,
            SyncEntityType::EntryState,
            &uid_str,
            &read_op,
        )
        .await
        .map_err(UnmuteEntryError::SyncEvent)?;

        let triage_hlc = self.next_hlc(now);
        let triage_op = SyncOp::UpdateEntryTriage {
            entry_uid: canonical_uid,
            filter_state: FilterState::Normal,
            relevance_score: None,
            filter_reason: None,
        };
        append_sync_event(
            &tx,
            self.device_id,
            &triage_hlc,
            SyncEntityType::EntryState,
            &uid_str,
            &triage_op,
        )
        .await
        .map_err(UnmuteEntryError::SyncEvent)?;

        tx.commit().await?;
        drop(conn);
        Ok(())
    }
}

async fn write_entry_triage_row(
    tx: &turso::transaction::Transaction<'_>,
    entry_id_str: &str,
    decision: &TriageDecision,
    now_ms: i64,
) -> Result<(), turso::Error> {
    let score_val = decision
        .relevance_score
        .map_or(Value::Null, |s| Value::Real(f64::from(s.value())));
    let reason_val = opt_text_param(decision.filter_reason.as_deref());
    let sql = if decision.filter_state == FilterState::Muted {
        "UPDATE entries
         SET filter_state = ?1, relevance_score = ?2, filter_reason = ?3,
             is_read = 1, read_at = COALESCE(read_at, ?4), updated_at = ?4
         WHERE id = ?5"
    } else {
        "UPDATE entries
         SET filter_state = ?1, relevance_score = ?2, filter_reason = ?3, updated_at = ?4
         WHERE id = ?5"
    };
    tx.execute(
        sql,
        (
            decision.filter_state.as_str(),
            score_val,
            reason_val,
            now_ms,
            entry_id_str,
        ),
    )
    .await?;
    Ok(())
}

fn upsert_op(rule: &TriageRule) -> SyncOp {
    SyncOp::UpsertTriageRule {
        rule_id: rule.id,
        feed_id: rule.feed_id,
        name: rule.name.clone(),
        action: rule.action,
        matcher: rule.matcher.clone(),
        enabled: rule.enabled,
    }
}

async fn active_feed_exists(
    tx: &turso::transaction::Transaction<'_>,
    feed_id: FeedId,
) -> Result<bool, turso::Error> {
    let mut rows = tx
        .query(
            "SELECT 1 FROM feeds WHERE id = ?1 AND deleted_at IS NULL LIMIT 1",
            [feed_id.to_string()],
        )
        .await?;
    Ok(rows.next().await?.is_some())
}

async fn load_active_rule_created_at(
    tx: &turso::transaction::Transaction<'_>,
    rule_id_str: &str,
) -> Result<Option<UnixMillis>, UpdateTriageRuleError> {
    let mut rows = tx
        .query(
            "SELECT created_at FROM triage_rules WHERE id = ?1 AND deleted_at IS NULL LIMIT 1",
            [rule_id_str],
        )
        .await?;
    rows.next()
        .await?
        .map(|row| rows::millis(&row, 0, "triage_rules.created_at").map_err(Into::into))
        .transpose()
}
