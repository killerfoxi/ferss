//! Persistent `turso` database store with transactional `sync_events` logging.

mod admin;
mod entries;
mod feeds;
mod folders;
mod migrations;
mod rows;
mod session;
mod triage;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use thiserror::Error;
use tokio::sync::Mutex;
use turso::transaction::Transaction;
use turso::{Builder, Connection};

use crate::domain::{
    DeviceId, EventId, HlcClock, HlcTimestamp, ParseHlcError, ParseIdError, SyncEntityType,
    SyncEvent, SyncOp, UnixMillis,
};
use crate::search::{OpenSearchIndexError, SearchIndex};

pub use admin::{ClearEntriesError, PurgeFeedError, StoreStatsError};
pub use entries::{
    FilterSeenEntriesError, IngestEntriesError, MarkAllReadError, PruneError, QueryStreamError,
    SaveFullTextError, SearchEntriesError, SetEntriesReadError,
};
pub use feeds::{
    ListFeedsError, RecordPollError, SubscribeFeedError, UnsubscribeFeedError, UpdateFeedError,
    UpdateFeedUrlError,
};
pub use folders::{
    CreateFolderError, DeleteFolderError, ListFoldersError, RenameFolderError, ReorderFoldersError,
};
pub use migrations::{MigrationError, SCHEMA_VERSION};
pub use rows::RowDecodeError;
pub use session::{ClearNewMarkersError, PreferencesError, SessionError, SidebarSummaryError};
pub use triage::{
    CreateTriageRuleError, DeleteTriageRuleError, ListTriageRulesError, UnmuteEntryError,
    UpdateEntryTriageError, UpdateTriageRuleError,
};

const DB_FILENAME: &str = "ferss.db";
const FTS_DIRNAME: &str = "fts";

/// Error returned when opening or initializing a [`Store`].
#[derive(Debug, Error)]
pub enum OpenStoreError {
    /// Failed to create the local data directory.
    #[error("failed to create data directory {}", path.display())]
    CreateDataDir {
        /// Directory path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed to open the `turso` database file or in-memory instance.
    #[error("failed to open database")]
    OpenDatabase(#[source] turso::Error),
    /// Failed to establish a database connection.
    #[error("failed to connect to database")]
    Connect(#[source] turso::Error),
    /// Failed to apply schema migrations.
    #[error(transparent)]
    Migration(#[from] MigrationError),
    /// Failed to read or initialize persistent metadata.
    #[error("failed to initialize store metadata")]
    Meta(#[source] turso::Error),
    /// Stored `device_id` in `meta` could not be parsed.
    #[error("stored device_id in meta table is invalid")]
    InvalidDeviceId(#[source] ParseIdError),
    /// Stored `hlc_ts` in `sync_events` could not be parsed.
    #[error("stored hlc_ts in sync_events is invalid")]
    InvalidHlc(#[source] ParseHlcError),
    /// Failed to open or create the Tantivy search index.
    #[error(transparent)]
    SearchIndex(#[from] OpenSearchIndexError),
    /// Failed to decode a metadata row.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
}

/// Error returned when listing unsynced events from `sync_events`.
#[derive(Debug, Error)]
pub enum ListSyncEventsError {
    /// Query execution failed.
    #[error("failed to query unsynced events")]
    Query(#[source] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
}

/// Primary storage handle coordinating `turso` SQL storage and the embedded Tantivy index.
pub struct Store {
    conn: Mutex<Connection>,
    device_id: DeviceId,
    clock: HlcClock,
    search: Arc<SearchIndex>,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Opens or creates a local persistent store under `data_dir` (`ferss.db` + `fts/`).
    ///
    /// # Errors
    /// Returns [`OpenStoreError`] if directory creation, database opening, migrations,
    /// metadata loading, or Tantivy initialization fails.
    pub async fn open_local(data_dir: &Path) -> Result<Self, OpenStoreError> {
        std::fs::create_dir_all(data_dir).map_err(|source| OpenStoreError::CreateDataDir {
            path: data_dir.to_path_buf(),
            source,
        })?;
        let db_path = data_dir.join(DB_FILENAME);
        let db_path_str = db_path.to_string_lossy();
        let db = Builder::new_local(&db_path_str)
            .build()
            .await
            .map_err(OpenStoreError::OpenDatabase)?;
        let conn = db.connect().map_err(OpenStoreError::Connect)?;
        drop(db);
        let search = SearchIndex::open_local(&data_dir.join(FTS_DIRNAME))?;
        Self::init(conn, search).await
    }

    /// Creates an ephemeral in-memory store backed by `:memory:` and a RAM Tantivy index.
    ///
    /// # Errors
    /// Returns [`OpenStoreError`] if database opening, migrations, or Tantivy initialization fails.
    pub async fn open_in_memory() -> Result<Self, OpenStoreError> {
        let db = Builder::new_local(":memory:")
            .build()
            .await
            .map_err(OpenStoreError::OpenDatabase)?;
        let conn = db.connect().map_err(OpenStoreError::Connect)?;
        drop(db);
        let search = SearchIndex::open_in_memory()?;
        Self::init(conn, search).await
    }

    async fn init(conn: Connection, search: SearchIndex) -> Result<Self, OpenStoreError> {
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .await
            .map_err(OpenStoreError::Meta)?;
        migrations::apply_migrations(&conn).await?;
        let device_id = load_or_init_device_id(&conn).await?;
        let last_hlc = load_max_hlc_ts(&conn).await?;
        let clock = HlcClock::seeded(device_id, last_hlc.as_ref());
        Ok(Self {
            conn: Mutex::new(conn),
            device_id,
            clock,
            search: Arc::new(search),
        })
    }

    /// Returns this store's persistent [`DeviceId`].
    #[must_use]
    pub const fn device_id(&self) -> DeviceId {
        self.device_id
    }

    /// Lists unsynced events from `sync_events` ordered by HLC timestamp ascending.
    ///
    /// # Errors
    /// Returns [`ListSyncEventsError`] if querying or decoding rows fails.
    pub async fn list_unsynced_events(
        &self,
        limit: u32,
    ) -> Result<Vec<SyncEvent>, ListSyncEventsError> {
        let conn = self.conn.lock().await;
        let sql = format!(
            "SELECT {} FROM sync_events WHERE synced_at IS NULL ORDER BY hlc_ts ASC LIMIT ?1",
            rows::SYNC_EVENT_COLUMNS
        );
        let mut results = conn
            .query(&sql, [i64::from(limit)])
            .await
            .map_err(ListSyncEventsError::Query)?;
        drop(conn);
        let mut events = Vec::new();
        while let Some(row) = results.next().await.map_err(ListSyncEventsError::Query)? {
            events.push(rows::decode_sync_event(&row)?);
        }
        Ok(events)
    }

    fn next_hlc(&self, now: UnixMillis) -> HlcTimestamp {
        self.clock.tick(now)
    }
}

async fn load_or_init_device_id(conn: &Connection) -> Result<DeviceId, OpenStoreError> {
    if let Some(raw) = read_meta(conn, "device_id")
        .await
        .map_err(OpenStoreError::Meta)?
    {
        return raw.parse().map_err(OpenStoreError::InvalidDeviceId);
    }
    let generated = DeviceId::new();
    write_meta(conn, "device_id", &generated.to_string())
        .await
        .map_err(OpenStoreError::Meta)?;
    Ok(generated)
}

async fn load_max_hlc_ts(conn: &Connection) -> Result<Option<HlcTimestamp>, OpenStoreError> {
    let mut results = conn
        .query("SELECT MAX(hlc_ts) FROM sync_events", ())
        .await
        .map_err(OpenStoreError::Meta)?;
    let Some(row) = results.next().await.map_err(OpenStoreError::Meta)? else {
        return Ok(None);
    };
    let raw = rows::opt_text(&row, 0, "sync_events.hlc_ts")?;
    raw.map(|s| s.parse().map_err(OpenStoreError::InvalidHlc))
        .transpose()
}

pub(crate) async fn read_meta(
    conn: &Connection,
    key: &str,
) -> Result<Option<String>, turso::Error> {
    let mut results = conn
        .query("SELECT value FROM meta WHERE key = ?1", [key])
        .await?;
    let Some(row) = results.next().await? else {
        return Ok(None);
    };
    // Non-TEXT metadata values are treated as absent.
    row.get_value(0).map(|val| match val {
        turso::Value::Text(s) => Some(s),
        _ => None,
    })
}

pub(crate) async fn write_meta(
    conn: &Connection,
    key: &str,
    value: &str,
) -> Result<(), turso::Error> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )
    .await?;
    Ok(())
}

pub(crate) async fn read_meta_millis(
    conn: &Connection,
    key: &str,
) -> Result<UnixMillis, turso::Error> {
    let value = read_meta(conn, key).await?;
    // Missing or malformed persisted timestamps default to the Unix epoch.
    Ok(value
        .and_then(|s| s.parse::<i64>().ok())
        .map_or(UnixMillis::EPOCH, UnixMillis::from_millis))
}

pub(crate) fn opt_text_param(value: Option<&str>) -> turso::Value {
    value.map_or(turso::Value::Null, |s| turso::Value::Text(s.to_owned()))
}

/// Error returned when serializing or inserting a `sync_events` row fails.
#[derive(Debug, Error)]
pub enum AppendSyncEventError {
    /// Payload serialization failed.
    #[error("failed to serialize sync event payload")]
    Serialize(#[from] serde_json::Error),
    /// Database insert failed.
    #[error("failed to insert sync event")]
    Insert(#[from] turso::Error),
}

pub(crate) async fn append_sync_event(
    tx: &Transaction<'_>,
    device_id: DeviceId,
    hlc_ts: &HlcTimestamp,
    entity_type: SyncEntityType,
    entity_id: &str,
    op: &SyncOp,
) -> Result<(), AppendSyncEventError> {
    let event_id = EventId::new();
    let payload_json = serde_json::to_string(op)?;
    tx.execute(
        "INSERT INTO sync_events (event_id, device_id, hlc_ts, entity_type, entity_id, op, payload_json, synced_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)",
        (
            event_id.to_string(),
            device_id.to_string(),
            hlc_ts.as_str(),
            entity_type.as_str(),
            entity_id,
            op.op_name(),
            payload_json,
        ),
    )
    .await?;
    Ok(())
}
