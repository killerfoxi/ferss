//! Idempotent SQL schema migrations for `turso`.

use thiserror::Error;
use turso::Connection;

/// Current database schema version stored in `meta.schema_version`.
pub const SCHEMA_VERSION: &str = "1";

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS folders (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    sort_order INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER
);

CREATE TABLE IF NOT EXISTS feeds (
    id TEXT PRIMARY KEY,
    feed_url TEXT NOT NULL UNIQUE,
    site_url TEXT,
    title TEXT NOT NULL,
    custom_title TEXT,
    folder_id TEXT REFERENCES folders(id),
    etag TEXT,
    last_modified TEXT,
    fetch_full_text INTEGER NOT NULL DEFAULT 0,
    poll_interval_secs INTEGER,
    next_poll_at INTEGER NOT NULL,
    last_fetched_at INTEGER,
    last_success_at INTEGER,
    consecutive_failures INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    pruned_before INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER
);

CREATE TABLE IF NOT EXISTS entries (
    id TEXT PRIMARY KEY,
    entry_uid TEXT NOT NULL UNIQUE,
    feed_id TEXT NOT NULL REFERENCES feeds(id),
    guid TEXT,
    url TEXT,
    title TEXT NOT NULL,
    author TEXT,
    summary_html TEXT,
    content_html TEXT,
    full_text_html TEXT,
    plain_text TEXT NOT NULL,
    published_at INTEGER NOT NULL,
    fetched_at INTEGER NOT NULL,
    is_read INTEGER NOT NULL DEFAULT 0,
    read_at INTEGER,
    is_starred INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS seen_entry_uids (
    entry_uid TEXT PRIMARY KEY,
    feed_id TEXT NOT NULL,
    pruned_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS sync_events (
    event_id TEXT PRIMARY KEY,
    device_id TEXT NOT NULL,
    hlc_ts TEXT NOT NULL,
    entity_type TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    op TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    synced_at INTEGER
);

CREATE INDEX IF NOT EXISTS idx_entries_feed_read_published
    ON entries (feed_id, is_read, published_at);

CREATE INDEX IF NOT EXISTS idx_entries_fetched_at
    ON entries (fetched_at);

CREATE INDEX IF NOT EXISTS idx_feeds_next_poll_at
    ON feeds (next_poll_at);

CREATE INDEX IF NOT EXISTS idx_sync_events_unsynced
    ON sync_events (synced_at, hlc_ts);
";

/// Error returned when applying database schema migrations fails.
#[derive(Debug, Error)]
#[error("failed to apply database schema migrations")]
pub struct MigrationError(#[from] turso::Error);

/// Applies all schema tables and indexes idempotently and records `schema_version`.
///
/// # Errors
/// Returns [`MigrationError`] if any DDL statement or metadata update fails.
pub async fn apply_migrations(conn: &Connection) -> Result<(), MigrationError> {
    conn.execute_batch(SCHEMA_SQL).await?;
    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [SCHEMA_VERSION],
    )
    .await?;
    Ok(())
}
