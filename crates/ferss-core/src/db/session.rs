//! Session-gap "New since last visit" watermark and sidebar/overview aggregation.

use std::collections::HashMap;
use std::time::Duration;

use thiserror::Error;
use turso::transaction::TransactionBehavior;

use crate::domain::{
    FeedOverview, FolderId, FolderOverview, ParseReadFilterError, ParseReadingFontError,
    ParseSortOrderError, ParseStreamViewModeError, ReadFilter, ReadingFont, SessionWatermark,
    SidebarSummary, SortOrder, StreamViewMode, UiPreferences, UnixMillis,
};

use super::{RowDecodeError, Store, read_meta, read_meta_millis, rows, write_meta};

const ACTIVITY_THROTTLE_MS: u64 = 60_000;
const PREF_DEFAULT_VIEW_KEY: &str = "pref_default_view";
const PREF_DEFAULT_FILTER_KEY: &str = "pref_default_filter";
const PREF_DEFAULT_SORT_KEY: &str = "pref_default_sort";
const PREF_READING_FONT_KEY: &str = "pref_reading_font";

/// Error returned when reading or persisting UI preferences fails.
#[derive(Debug, Error)]
pub enum PreferencesError {
    /// Database operation failed.
    #[error("failed to access UI preferences")]
    Database(#[from] turso::Error),
    /// Stored default view mode could not be parsed.
    #[error("stored default view preference is invalid")]
    InvalidView(#[from] ParseStreamViewModeError),
    /// Stored default read filter could not be parsed.
    #[error("stored default filter preference is invalid")]
    InvalidFilter(#[from] ParseReadFilterError),
    /// Stored default sort order could not be parsed.
    #[error("stored default sort preference is invalid")]
    InvalidSort(#[from] ParseSortOrderError),
    /// Stored reading font preference could not be parsed.
    #[error("stored reading font preference is invalid")]
    InvalidReadingFont(#[from] ParseReadingFontError),
}

/// Error returned when reading or updating session watermark timestamps fails.
#[derive(Debug, Error)]
pub enum SessionError {
    /// Database operation failed.
    #[error("failed to update session watermark")]
    Database(#[from] turso::Error),
}

/// Error returned when manually clearing "New since last visit" markers fails.
#[derive(Debug, Error)]
pub enum ClearNewMarkersError {
    /// Database operation failed.
    #[error("failed to clear new markers")]
    Database(#[from] turso::Error),
}

/// Error returned when computing the sidebar and Home Overview summary fails.
#[derive(Debug, Error)]
pub enum SidebarSummaryError {
    /// Database query failed.
    #[error("failed to compute sidebar summary")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
}

impl Store {
    /// Advances the session-gap watermark based on user activity at `now`.
    ///
    /// If the gap since the previous recorded activity exceeds `session_gap`, `last_visit_at`
    /// is snapshotted to that previous activity timestamp. Updates to `last_activity_at` within
    /// the same session are throttled to 60 seconds.
    ///
    /// # Errors
    /// Returns [`SessionError`] if reading or writing `meta` fails.
    pub async fn touch_session(
        &self,
        now: UnixMillis,
        session_gap: Duration,
    ) -> Result<SessionWatermark, SessionError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let mut last_visit_at = read_meta_millis(&tx, "last_visit_at").await?;
        let mut last_activity_at = read_meta_millis(&tx, "last_activity_at").await?;
        let gap_ms = u64::try_from(session_gap.as_millis()).unwrap_or(u64::MAX);

        let gap_exceeded =
            last_activity_at > UnixMillis::EPOCH && now.millis_since(last_activity_at) > gap_ms;
        if gap_exceeded {
            last_visit_at = last_activity_at;
            last_activity_at = now;
            write_meta(&tx, "last_visit_at", &last_visit_at.as_millis().to_string()).await?;
            write_meta(
                &tx,
                "last_activity_at",
                &last_activity_at.as_millis().to_string(),
            )
            .await?;
        } else if last_activity_at == UnixMillis::EPOCH
            || now.millis_since(last_activity_at) >= ACTIVITY_THROTTLE_MS
        {
            last_activity_at = now;
            write_meta(
                &tx,
                "last_activity_at",
                &last_activity_at.as_millis().to_string(),
            )
            .await?;
        }

        tx.commit().await?;
        drop(conn);
        Ok(SessionWatermark {
            last_visit_at,
            last_activity_at,
        })
    }

    /// Reads the current session-gap watermark without mutating activity timestamps.
    ///
    /// # Errors
    /// Returns [`SessionError`] if reading `meta` fails.
    pub async fn session_watermark(&self) -> Result<SessionWatermark, SessionError> {
        let conn = self.conn.lock().await;
        let last_visit_at = read_meta_millis(&conn, "last_visit_at").await?;
        let last_activity_at = read_meta_millis(&conn, "last_activity_at").await?;
        drop(conn);
        Ok(SessionWatermark {
            last_visit_at,
            last_activity_at,
        })
    }

    /// Manually clears all "New since last visit" markers by setting `last_visit_at = now`.
    ///
    /// # Errors
    /// Returns [`ClearNewMarkersError`] if updating `meta` fails.
    pub async fn clear_new_markers(&self, now: UnixMillis) -> Result<(), ClearNewMarkersError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let last_activity_at = read_meta_millis(&tx, "last_activity_at").await?;
        let next_activity = last_activity_at.max(now);
        write_meta(&tx, "last_visit_at", &now.as_millis().to_string()).await?;
        write_meta(
            &tx,
            "last_activity_at",
            &next_activity.as_millis().to_string(),
        )
        .await?;
        tx.commit().await?;
        drop(conn);
        Ok(())
    }

    /// Builds the complete sidebar and Home Overview snapshot with accurate unread/new counts.
    ///
    /// # Errors
    /// Returns [`SidebarSummaryError`] if querying or decoding fails.
    pub async fn sidebar_summary(&self) -> Result<SidebarSummary, SidebarSummaryError> {
        let conn = self.conn.lock().await;
        let last_visit_at = read_meta_millis(&conn, "last_visit_at").await?;

        let folder_sql = format!(
            "SELECT {} FROM folders WHERE deleted_at IS NULL ORDER BY sort_order ASC, LOWER(name) ASC",
            rows::FOLDER_COLUMNS
        );
        let mut folder_rows = conn.query(&folder_sql, ()).await?;
        let mut folders = Vec::new();
        while let Some(row) = folder_rows.next().await? {
            folders.push(FolderOverview {
                folder: rows::decode_folder(&row)?,
                unread_count: 0,
                new_count: 0,
                feeds: Vec::new(),
            });
        }
        drop(folder_rows);

        let folder_index: HashMap<FolderId, usize> = folders
            .iter()
            .enumerate()
            .map(|(idx, overview)| (overview.folder.id, idx))
            .collect();

        let feed_sql = format!(
            "SELECT {},
                    COALESCE(SUM(CASE WHEN e.feed_id IS NOT NULL AND e.is_read = 0 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN e.feed_id IS NOT NULL AND e.is_read = 0 AND e.fetched_at > ?1 THEN 1 ELSE 0 END), 0),
                    COUNT(e.feed_id),
                    COALESCE(SUM(CASE WHEN e.feed_id IS NOT NULL AND e.filter_state = 'muted' THEN 1 ELSE 0 END), 0)
             FROM feeds f
             LEFT JOIN entries e ON e.feed_id = f.id
             WHERE f.deleted_at IS NULL
             GROUP BY f.id
             ORDER BY LOWER(COALESCE(f.custom_title, f.title)) ASC, f.feed_url ASC",
            rows::FEED_COLUMNS
                .split(", ")
                .map(|col| format!("f.{col}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let mut feed_rows = conn.query(&feed_sql, [last_visit_at.as_millis()]).await?;
        drop(conn);
        let mut uncategorized = Vec::new();
        let mut total_unread = 0u64;
        let mut total_new = 0u64;
        let mut total_filtered = 0u64;

        while let Some(row) = feed_rows.next().await? {
            let feed = rows::decode_feed(&row)?;
            let unread_count = rows::unsigned(&row, 17, "unread_count")?;
            let new_count = rows::unsigned(&row, 18, "new_count")?;
            let total_count = rows::unsigned(&row, 19, "total_count")?;
            let filtered_count = rows::unsigned(&row, 20, "filtered_count")?;
            total_unread = total_unread.saturating_add(unread_count);
            total_new = total_new.saturating_add(new_count);
            total_filtered = total_filtered.saturating_add(filtered_count);

            let overview = FeedOverview {
                feed,
                unread_count,
                new_count,
                total_count,
            };
            match overview
                .feed
                .folder_id
                .and_then(|id| folder_index.get(&id).copied())
            {
                Some(idx) => {
                    folders[idx].unread_count =
                        folders[idx].unread_count.saturating_add(unread_count);
                    folders[idx].new_count = folders[idx].new_count.saturating_add(new_count);
                    folders[idx].feeds.push(overview);
                }
                None => uncategorized.push(overview),
            }
        }

        Ok(SidebarSummary {
            total_unread,
            total_new,
            total_filtered,
            folders,
            uncategorized,
        })
    }

    /// Reads persisted UI reading preferences, falling back to [`Default`] for unset keys.
    ///
    /// # Errors
    /// Returns [`PreferencesError`] if querying `meta` fails or a stored value is invalid.
    pub async fn ui_preferences(&self) -> Result<UiPreferences, PreferencesError> {
        let conn = self.conn.lock().await;
        let raw_view = read_meta(&conn, PREF_DEFAULT_VIEW_KEY).await?;
        let raw_filter = read_meta(&conn, PREF_DEFAULT_FILTER_KEY).await?;
        let raw_sort = read_meta(&conn, PREF_DEFAULT_SORT_KEY).await?;
        let raw_font = read_meta(&conn, PREF_READING_FONT_KEY).await?;
        drop(conn);

        Ok(UiPreferences {
            default_view: raw_view
                .map(|raw| raw.parse::<StreamViewMode>())
                .transpose()?
                .unwrap_or_default(),
            default_filter: raw_filter
                .map(|raw| raw.parse::<ReadFilter>())
                .transpose()?
                .unwrap_or_default(),
            default_sort: raw_sort
                .map(|raw| raw.parse::<SortOrder>())
                .transpose()?
                .unwrap_or_default(),
            reading_font: raw_font
                .map(|raw| raw.parse::<ReadingFont>())
                .transpose()?
                .unwrap_or_default(),
        })
    }

    /// Atomically persists UI reading preferences in a single `Immediate` transaction.
    ///
    /// # Errors
    /// Returns [`PreferencesError`] if writing `meta` or committing the transaction fails.
    pub async fn save_ui_preferences(
        &self,
        prefs: UiPreferences,
    ) -> Result<UiPreferences, PreferencesError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        write_meta(&tx, PREF_DEFAULT_VIEW_KEY, prefs.default_view.as_str()).await?;
        write_meta(&tx, PREF_DEFAULT_FILTER_KEY, prefs.default_filter.as_str()).await?;
        write_meta(&tx, PREF_DEFAULT_SORT_KEY, prefs.default_sort.as_str()).await?;
        write_meta(&tx, PREF_READING_FONT_KEY, prefs.reading_font.as_str()).await?;
        tx.commit().await?;
        drop(conn);
        Ok(prefs)
    }
}
