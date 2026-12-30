//! Idempotent SQL schema migrations for `turso`.

use thiserror::Error;
use turso::Connection;

/// Current database schema version stored in `meta.schema_version`.
pub const SCHEMA_VERSION: &str = "2";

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
    filter_state TEXT NOT NULL DEFAULT 'normal',
    relevance_score REAL,
    filter_reason TEXT,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS triage_rules (
    id TEXT PRIMARY KEY,
    feed_id TEXT REFERENCES feeds(id),
    name TEXT NOT NULL,
    action TEXT NOT NULL,
    matcher_json TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER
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

const V2_INDEX_SQL: &str = "
CREATE INDEX IF NOT EXISTS idx_entries_filter_state_published
    ON entries (filter_state, published_at DESC);

CREATE INDEX IF NOT EXISTS idx_entries_feed_counts
    ON entries (feed_id, is_read, fetched_at, filter_state);

CREATE INDEX IF NOT EXISTS idx_triage_rules_active
    ON triage_rules (deleted_at, feed_id, created_at);
";

const V2_ENTRY_COLUMNS: &[(&str, &str)] = &[
    ("filter_state", "TEXT NOT NULL DEFAULT 'normal'"),
    ("relevance_score", "REAL"),
    ("filter_reason", "TEXT"),
];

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
    ensure_v2_entry_columns(conn).await?;
    conn.execute_batch(V2_INDEX_SQL).await?;
    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [SCHEMA_VERSION],
    )
    .await?;
    Ok(())
}

async fn ensure_v2_entry_columns(conn: &Connection) -> Result<(), turso::Error> {
    let mut existing = std::collections::HashSet::new();
    let mut rows = conn.query("PRAGMA table_info(entries)", ()).await?;
    while let Some(row) = rows.next().await? {
        if let turso::Value::Text(name) = row.get_value(1)? {
            existing.insert(name);
        }
    }
    drop(rows);

    for &(column, definition) in V2_ENTRY_COLUMNS {
        if !existing.contains(column) {
            let sql = format!("ALTER TABLE entries ADD COLUMN {column} {definition}");
            conn.execute_batch(&sql).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn migrates_v1_entries_table_idempotently() -> Result<(), Box<dyn std::error::Error>> {
        let db = turso::Builder::new_local(":memory:").build().await?;
        let conn = db.connect()?;
        drop(db);
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO meta (key, value) VALUES ('schema_version', '1');
             CREATE TABLE folders (
                 id TEXT PRIMARY KEY, name TEXT NOT NULL, sort_order INTEGER NOT NULL DEFAULT 0,
                 created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, deleted_at INTEGER
             );
             CREATE TABLE feeds (
                 id TEXT PRIMARY KEY, feed_url TEXT NOT NULL UNIQUE, site_url TEXT,
                 title TEXT NOT NULL, custom_title TEXT, folder_id TEXT REFERENCES folders(id),
                 etag TEXT, last_modified TEXT, fetch_full_text INTEGER NOT NULL DEFAULT 0,
                 poll_interval_secs INTEGER, next_poll_at INTEGER NOT NULL,
                 last_fetched_at INTEGER, last_success_at INTEGER,
                 consecutive_failures INTEGER NOT NULL DEFAULT 0, last_error TEXT,
                 pruned_before INTEGER, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
                 deleted_at INTEGER
             );
             CREATE TABLE entries (
                 id TEXT PRIMARY KEY, entry_uid TEXT NOT NULL UNIQUE,
                 feed_id TEXT NOT NULL REFERENCES feeds(id), guid TEXT, url TEXT,
                 title TEXT NOT NULL, author TEXT, summary_html TEXT, content_html TEXT,
                 full_text_html TEXT, plain_text TEXT NOT NULL, published_at INTEGER NOT NULL,
                 fetched_at INTEGER NOT NULL, is_read INTEGER NOT NULL DEFAULT 0, read_at INTEGER,
                 is_starred INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL
             );
             INSERT INTO feeds (id, feed_url, title, next_poll_at, created_at, updated_at)
             VALUES ('f1', 'https://example.com/feed.xml', 'Example', 1, 1, 1);
             INSERT INTO entries (id, entry_uid, feed_id, title, plain_text, published_at, fetched_at, updated_at)
             VALUES ('e1', 'uid1', 'f1', 'Hello', 'World', 1, 1, 1);",
        )
        .await?;

        apply_migrations(&conn).await?;
        // Second pass must remain completely idempotent.
        apply_migrations(&conn).await?;

        let mut rows = conn
            .query(
                "SELECT filter_state, relevance_score, filter_reason FROM entries WHERE id = 'e1'",
                (),
            )
            .await?;
        let row = rows.next().await?.ok_or("missing migrated row")?;
        assert_eq!(row.get_value(0)?, turso::Value::Text("normal".to_owned()));
        assert_eq!(row.get_value(1)?, turso::Value::Null);
        assert_eq!(row.get_value(2)?, turso::Value::Null);

        let mut ver_rows = conn
            .query("SELECT value FROM meta WHERE key = 'schema_version'", ())
            .await?;
        let ver_row = ver_rows.next().await?.ok_or("missing schema_version")?;
        assert_eq!(ver_row.get_value(0)?, turso::Value::Text("2".to_owned()));
        Ok(())
    }
}
