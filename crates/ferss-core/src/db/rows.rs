//! Typed decoding helpers converting `turso::Row` values into domain types.

use std::str::FromStr;

use thiserror::Error;
use turso::{Row, Value};

use crate::domain::{
    ArticleUrl, ConfidenceOutOfRangeError, ConfidenceScore, DeviceId, EntryId, EntryUid, EventId,
    Feed, FeedId, FeedTitle, FeedUrl, FilterState, Folder, FolderId, FolderName, FullTextMode,
    HlcTimestamp, ParseEntryUidError, ParseFeedTitleError, ParseFilterStateError,
    ParseFolderNameError, ParseHlcError, ParseIdError, ParseRulePatternError,
    ParseSyncEntityTypeError, ParseTriageActionError, ParseUrlError, ReadState, RulePattern,
    SanitizedHtml, StreamEntry, SyncEntityType, SyncEvent, SyncOp, TriageAction, TriageMatcher,
    TriageRule, TriageRuleId, UnixMillis,
};

/// Error returned when a database row contains an unexpected column type or invalid domain value.
#[derive(Debug, Error)]
pub enum RowDecodeError {
    /// Failed to read a column from the `turso` row.
    #[error("failed to read column '{column}'")]
    ColumnRead {
        /// Logical column name being decoded.
        column: &'static str,
        /// Underlying `turso` error.
        #[source]
        source: turso::Error,
    },
    /// Column contained an unexpected SQLite storage class.
    #[error("column '{column}' expected {expected}, found {actual}")]
    TypeMismatch {
        /// Logical column name.
        column: &'static str,
        /// Expected SQLite type.
        expected: &'static str,
        /// Actual value type name.
        actual: &'static str,
    },
    /// UUID-backed identifier column failed to parse.
    #[error("column '{column}' contains an invalid identifier")]
    InvalidId {
        /// Logical column name.
        column: &'static str,
        /// Underlying parse error.
        #[source]
        source: ParseIdError,
    },
    /// `entry_uid` column failed to parse.
    #[error("column '{column}' contains an invalid entry UID")]
    InvalidEntryUid {
        /// Logical column name.
        column: &'static str,
        /// Underlying parse error.
        #[source]
        source: ParseEntryUidError,
    },
    /// URL column failed to parse.
    #[error("column '{column}' contains an invalid URL")]
    InvalidUrl {
        /// Logical column name.
        column: &'static str,
        /// Underlying parse error.
        #[source]
        source: ParseUrlError,
    },
    /// Folder name column failed validation.
    #[error("column '{column}' contains an invalid folder name")]
    InvalidFolderName {
        /// Logical column name.
        column: &'static str,
        /// Underlying parse error.
        #[source]
        source: ParseFolderNameError,
    },
    /// Feed title column failed validation.
    #[error("column '{column}' contains an invalid feed title")]
    InvalidFeedTitle {
        /// Logical column name.
        column: &'static str,
        /// Underlying parse error.
        #[source]
        source: ParseFeedTitleError,
    },
    /// HLC timestamp column failed validation.
    #[error("column '{column}' contains an invalid HLC timestamp")]
    InvalidHlc {
        /// Logical column name.
        column: &'static str,
        /// Underlying parse error.
        #[source]
        source: ParseHlcError,
    },
    /// `sync_events.entity_type` contained an unrecognized value.
    #[error(transparent)]
    InvalidEntityType(#[from] ParseSyncEntityTypeError),
    /// Entry `is_read` flag and `read_at` timestamp were inconsistent.
    #[error("inconsistent entry read state: is_read={is_read}, read_at={read_at:?}")]
    InvalidReadState {
        /// Stored `is_read` flag.
        is_read: bool,
        /// Stored `read_at` timestamp.
        read_at: Option<UnixMillis>,
    },
    /// `sync_events.payload_json` failed to deserialize into [`SyncOp`].
    #[error("failed to deserialize sync event payload")]
    InvalidSyncPayload(#[source] serde_json::Error),
    /// `entries.filter_state` contained an unrecognized value.
    #[error(transparent)]
    InvalidFilterState(#[from] ParseFilterStateError),
    /// `entries.relevance_score` was non-finite or outside `0.0..=1.0`.
    #[error("column '{column}' contains an invalid confidence score")]
    InvalidConfidence {
        /// Logical column name.
        column: &'static str,
        /// Underlying bounds error.
        #[source]
        source: ConfidenceOutOfRangeError,
    },
    /// `triage_rules.name` failed validation.
    #[error("column '{column}' contains an invalid rule name")]
    InvalidRulePattern {
        /// Logical column name.
        column: &'static str,
        /// Underlying parse error.
        #[source]
        source: ParseRulePatternError,
    },
    /// `triage_rules.action` contained an unrecognized value.
    #[error(transparent)]
    InvalidTriageAction(#[from] ParseTriageActionError),
    /// `triage_rules.matcher_json` failed to deserialize into [`TriageMatcher`].
    #[error("failed to deserialize triage rule matcher")]
    InvalidTriageMatcher(#[source] serde_json::Error),
    /// `feeds.fetch_full_text` contained an unrecognized integer mode.
    #[error("column '{column}' contains an invalid full_text_mode integer {value}")]
    InvalidFullTextMode {
        /// Logical column name.
        column: &'static str,
        /// Unrecognized stored integer.
        value: i64,
    },
}

const fn value_type_name(val: &Value) -> &'static str {
    match val {
        Value::Null => "NULL",
        Value::Integer(_) => "INTEGER",
        Value::Real(_) => "REAL",
        Value::Text(_) => "TEXT",
        Value::Blob(_) => "BLOB",
    }
}

pub fn text(row: &Row, idx: usize, column: &'static str) -> Result<String, RowDecodeError> {
    let value = row
        .get_value(idx)
        .map_err(|source| RowDecodeError::ColumnRead { column, source })?;
    match value {
        Value::Text(s) => Ok(s),
        other => Err(RowDecodeError::TypeMismatch {
            column,
            expected: "TEXT",
            actual: value_type_name(&other),
        }),
    }
}

pub fn opt_text(
    row: &Row,
    idx: usize,
    column: &'static str,
) -> Result<Option<String>, RowDecodeError> {
    let value = row
        .get_value(idx)
        .map_err(|source| RowDecodeError::ColumnRead { column, source })?;
    match value {
        Value::Null => Ok(None),
        Value::Text(s) => Ok(Some(s)),
        other => Err(RowDecodeError::TypeMismatch {
            column,
            expected: "TEXT or NULL",
            actual: value_type_name(&other),
        }),
    }
}

pub fn integer(row: &Row, idx: usize, column: &'static str) -> Result<i64, RowDecodeError> {
    let value = row
        .get_value(idx)
        .map_err(|source| RowDecodeError::ColumnRead { column, source })?;
    match value {
        Value::Integer(n) => Ok(n),
        other => Err(RowDecodeError::TypeMismatch {
            column,
            expected: "INTEGER",
            actual: value_type_name(&other),
        }),
    }
}

pub fn opt_integer(
    row: &Row,
    idx: usize,
    column: &'static str,
) -> Result<Option<i64>, RowDecodeError> {
    let value = row
        .get_value(idx)
        .map_err(|source| RowDecodeError::ColumnRead { column, source })?;
    match value {
        Value::Null => Ok(None),
        Value::Integer(n) => Ok(Some(n)),
        other => Err(RowDecodeError::TypeMismatch {
            column,
            expected: "INTEGER or NULL",
            actual: value_type_name(&other),
        }),
    }
}

pub fn unsigned(row: &Row, idx: usize, column: &'static str) -> Result<u64, RowDecodeError> {
    let value = integer(row, idx, column)?;
    Ok(u64::try_from(value).unwrap_or(0))
}

pub fn flag(row: &Row, idx: usize, column: &'static str) -> Result<bool, RowDecodeError> {
    Ok(integer(row, idx, column)? != 0)
}

pub fn full_text_mode(
    row: &Row,
    idx: usize,
    column: &'static str,
) -> Result<FullTextMode, RowDecodeError> {
    let raw = integer(row, idx, column)?;
    FullTextMode::from_sql_int(raw)
        .ok_or(RowDecodeError::InvalidFullTextMode { column, value: raw })
}

pub fn millis(row: &Row, idx: usize, column: &'static str) -> Result<UnixMillis, RowDecodeError> {
    integer(row, idx, column).map(UnixMillis::from_millis)
}

pub fn opt_millis(
    row: &Row,
    idx: usize,
    column: &'static str,
) -> Result<Option<UnixMillis>, RowDecodeError> {
    Ok(opt_integer(row, idx, column)?.map(UnixMillis::from_millis))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "SQLite REAL stores IEEE 754 f64; confidence scores are normalized to 0.0..=1.0 f32"
)]
pub fn opt_confidence(
    row: &Row,
    idx: usize,
    column: &'static str,
) -> Result<Option<ConfidenceScore>, RowDecodeError> {
    let value = row
        .get_value(idx)
        .map_err(|source| RowDecodeError::ColumnRead { column, source })?;
    let raw = match value {
        Value::Null => return Ok(None),
        Value::Real(v) => v as f32,
        Value::Integer(n) => n as f32,
        other => {
            return Err(RowDecodeError::TypeMismatch {
                column,
                expected: "REAL or NULL",
                actual: value_type_name(&other),
            });
        }
    };
    ConfidenceScore::new(raw)
        .map(Some)
        .map_err(|source| RowDecodeError::InvalidConfidence { column, source })
}

pub fn parse_id<T: FromStr<Err = ParseIdError>>(
    row: &Row,
    idx: usize,
    column: &'static str,
) -> Result<T, RowDecodeError> {
    text(row, idx, column)?
        .parse()
        .map_err(|source| RowDecodeError::InvalidId { column, source })
}

pub fn parse_opt_id<T: FromStr<Err = ParseIdError>>(
    row: &Row,
    idx: usize,
    column: &'static str,
) -> Result<Option<T>, RowDecodeError> {
    opt_text(row, idx, column)?
        .map(|s| {
            s.parse()
                .map_err(|source| RowDecodeError::InvalidId { column, source })
        })
        .transpose()
}

fn parse_opt_url(
    row: &Row,
    idx: usize,
    column: &'static str,
) -> Result<Option<ArticleUrl>, RowDecodeError> {
    opt_text(row, idx, column)?
        .map(|s| {
            s.parse::<ArticleUrl>()
                .map_err(|source| RowDecodeError::InvalidUrl { column, source })
        })
        .transpose()
}

fn parse_opt_feed_title(
    row: &Row,
    idx: usize,
    column: &'static str,
) -> Result<Option<FeedTitle>, RowDecodeError> {
    opt_text(row, idx, column)?
        .map(|s| {
            s.parse::<FeedTitle>()
                .map_err(|source| RowDecodeError::InvalidFeedTitle { column, source })
        })
        .transpose()
}

pub const FOLDER_COLUMNS: &str = "id, name, sort_order, created_at, updated_at";

pub fn decode_folder(row: &Row) -> Result<Folder, RowDecodeError> {
    Ok(Folder {
        id: parse_id::<FolderId>(row, 0, "folders.id")?,
        name: text(row, 1, "folders.name")?
            .parse::<FolderName>()
            .map_err(|source| RowDecodeError::InvalidFolderName {
                column: "folders.name",
                source,
            })?,
        sort_order: integer(row, 2, "folders.sort_order")?,
        created_at: millis(row, 3, "folders.created_at")?,
        updated_at: millis(row, 4, "folders.updated_at")?,
    })
}

pub const FEED_COLUMNS: &str = "id, feed_url, site_url, title, custom_title, folder_id, \
     etag, last_modified, fetch_full_text, poll_interval_secs, next_poll_at, \
     last_fetched_at, last_success_at, consecutive_failures, last_error, \
     created_at, updated_at";

pub fn decode_feed(row: &Row) -> Result<Feed, RowDecodeError> {
    // Negative poll intervals are ignored in favor of the global default.
    let poll_interval_secs =
        opt_integer(row, 9, "feeds.poll_interval_secs")?.and_then(|v| u64::try_from(v).ok());
    let consecutive_failures =
        u32::try_from(integer(row, 13, "feeds.consecutive_failures")?.max(0)).unwrap_or(u32::MAX);

    Ok(Feed {
        id: parse_id::<FeedId>(row, 0, "feeds.id")?,
        feed_url: text(row, 1, "feeds.feed_url")?
            .parse::<FeedUrl>()
            .map_err(|source| RowDecodeError::InvalidUrl {
                column: "feeds.feed_url",
                source,
            })?,
        site_url: parse_opt_url(row, 2, "feeds.site_url")?,
        title: text(row, 3, "feeds.title")?
            .parse::<FeedTitle>()
            .map_err(|source| RowDecodeError::InvalidFeedTitle {
                column: "feeds.title",
                source,
            })?,
        custom_title: parse_opt_feed_title(row, 4, "feeds.custom_title")?,
        folder_id: parse_opt_id::<FolderId>(row, 5, "feeds.folder_id")?,
        etag: opt_text(row, 6, "feeds.etag")?,
        last_modified: opt_text(row, 7, "feeds.last_modified")?,
        full_text_mode: full_text_mode(row, 8, "feeds.fetch_full_text")?,
        poll_interval_secs,
        next_poll_at: millis(row, 10, "feeds.next_poll_at")?,
        last_fetched_at: opt_millis(row, 11, "feeds.last_fetched_at")?,
        last_success_at: opt_millis(row, 12, "feeds.last_success_at")?,
        consecutive_failures,
        last_error: opt_text(row, 14, "feeds.last_error")?,
        created_at: millis(row, 15, "feeds.created_at")?,
        updated_at: millis(row, 16, "feeds.updated_at")?,
    })
}

pub const STREAM_ENTRY_COLUMNS: &str = "e.id, e.entry_uid, e.feed_id, \
     COALESCE(f.custom_title, f.title), e.guid, e.url, e.title, e.author, \
     e.summary_html, e.content_html, e.full_text_html, e.plain_text, \
     e.published_at, e.fetched_at, e.is_read, e.read_at, e.filter_state, \
     e.relevance_score, e.filter_reason, e.updated_at, f.fetch_full_text";

pub fn decode_stream_entry(
    row: &Row,
    last_visit_at: UnixMillis,
) -> Result<StreamEntry, RowDecodeError> {
    let fetched_at = millis(row, 13, "entries.fetched_at")?;
    let is_read = flag(row, 14, "entries.is_read")?;
    let read_at = opt_millis(row, 15, "entries.read_at")?;
    let read_state = match (is_read, read_at) {
        (false, None) => ReadState::Unread,
        (true, Some(ts)) => ReadState::Read { read_at: ts },
        (is_read, read_at) => {
            return Err(RowDecodeError::InvalidReadState { is_read, read_at });
        }
    };
    let filter_state = text(row, 16, "entries.filter_state")?.parse::<FilterState>()?;
    let relevance_score = opt_confidence(row, 17, "entries.relevance_score")?;
    let filter_reason = opt_text(row, 18, "entries.filter_reason")?;

    Ok(StreamEntry {
        id: parse_id::<EntryId>(row, 0, "entries.id")?,
        entry_uid: text(row, 1, "entries.entry_uid")?
            .parse::<EntryUid>()
            .map_err(|source| RowDecodeError::InvalidEntryUid {
                column: "entries.entry_uid",
                source,
            })?,
        feed_id: parse_id::<FeedId>(row, 2, "entries.feed_id")?,
        feed_title: text(row, 3, "feeds.display_title")?
            .parse::<FeedTitle>()
            .map_err(|source| RowDecodeError::InvalidFeedTitle {
                column: "feeds.display_title",
                source,
            })?,
        guid: opt_text(row, 4, "entries.guid")?,
        url: parse_opt_url(row, 5, "entries.url")?,
        title: text(row, 6, "entries.title")?,
        author: opt_text(row, 7, "entries.author")?,
        summary_html: opt_text(row, 8, "entries.summary_html")?.map(SanitizedHtml::from_sanitized),
        content_html: opt_text(row, 9, "entries.content_html")?.map(SanitizedHtml::from_sanitized),
        full_text_html: opt_text(row, 10, "entries.full_text_html")?
            .map(SanitizedHtml::from_sanitized),
        plain_text: text(row, 11, "entries.plain_text")?,
        published_at: millis(row, 12, "entries.published_at")?,
        fetched_at,
        read_state,
        is_new: !read_state.is_read() && fetched_at > last_visit_at,
        filter_state,
        relevance_score,
        filter_reason,
        updated_at: millis(row, 19, "entries.updated_at")?,
        full_text_mode: full_text_mode(row, 20, "feeds.fetch_full_text")?,
    })
}

pub const TRIAGE_RULE_COLUMNS: &str =
    "id, feed_id, name, action, matcher_json, enabled, created_at, updated_at";

pub fn decode_triage_rule(row: &Row) -> Result<TriageRule, RowDecodeError> {
    let matcher_json = text(row, 4, "triage_rules.matcher_json")?;
    let matcher = serde_json::from_str::<TriageMatcher>(&matcher_json)
        .map_err(RowDecodeError::InvalidTriageMatcher)?;

    Ok(TriageRule {
        id: parse_id::<TriageRuleId>(row, 0, "triage_rules.id")?,
        feed_id: parse_opt_id::<FeedId>(row, 1, "triage_rules.feed_id")?,
        name: text(row, 2, "triage_rules.name")?
            .parse::<RulePattern>()
            .map_err(|source| RowDecodeError::InvalidRulePattern {
                column: "triage_rules.name",
                source,
            })?,
        action: text(row, 3, "triage_rules.action")?.parse::<TriageAction>()?,
        matcher,
        enabled: flag(row, 5, "triage_rules.enabled")?,
        created_at: millis(row, 6, "triage_rules.created_at")?,
        updated_at: millis(row, 7, "triage_rules.updated_at")?,
    })
}

pub const SYNC_EVENT_COLUMNS: &str =
    "event_id, device_id, hlc_ts, entity_type, entity_id, payload_json, synced_at";

pub fn decode_sync_event(row: &Row) -> Result<SyncEvent, RowDecodeError> {
    let entity_type = text(row, 3, "sync_events.entity_type")?.parse::<SyncEntityType>()?;
    let payload_json = text(row, 5, "sync_events.payload_json")?;
    let op = serde_json::from_str::<SyncOp>(&payload_json)
        .map_err(RowDecodeError::InvalidSyncPayload)?;

    Ok(SyncEvent {
        event_id: parse_id::<EventId>(row, 0, "sync_events.event_id")?,
        device_id: parse_id::<DeviceId>(row, 1, "sync_events.device_id")?,
        hlc_ts: text(row, 2, "sync_events.hlc_ts")?
            .parse::<HlcTimestamp>()
            .map_err(|source| RowDecodeError::InvalidHlc {
                column: "sync_events.hlc_ts",
                source,
            })?,
        entity_type,
        entity_id: text(row, 4, "sync_events.entity_id")?,
        op,
        synced_at: opt_millis(row, 6, "sync_events.synced_at")?,
    })
}
