//! Folder CRUD operations with soft-delete tombstones and `sync_events` emission.

use std::collections::HashSet;

use thiserror::Error;
use turso::transaction::TransactionBehavior;

use crate::domain::{Folder, FolderId, FolderName, SyncEntityType, SyncOp, UnixMillis};

use super::{AppendSyncEventError, RowDecodeError, Store, append_sync_event, rows};

/// Error returned when creating a folder fails.
#[derive(Debug, Error)]
pub enum CreateFolderError {
    /// An active folder with the same name already exists.
    #[error("folder '{name}' already exists")]
    AlreadyExists {
        /// Conflicting folder name.
        name: String,
    },
    /// Database operation failed.
    #[error("failed to create folder")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
    /// Failed to serialize or write the sync event.
    #[error("failed to record create_folder sync event")]
    SyncEvent(#[source] AppendSyncEventError),
}

/// Error returned when renaming a folder fails.
#[derive(Debug, Error)]
pub enum RenameFolderError {
    /// No active folder matched the given ID.
    #[error("folder {folder_id} not found")]
    NotFound {
        /// Missing folder ID.
        folder_id: FolderId,
    },
    /// Another active folder already uses the target name.
    #[error("folder '{name}' already exists")]
    AlreadyExists {
        /// Conflicting folder name.
        name: String,
    },
    /// Database operation failed.
    #[error("failed to rename folder")]
    Database(#[from] turso::Error),
    /// Failed to serialize or write the sync event.
    #[error("failed to record rename_folder sync event")]
    SyncEvent(#[source] AppendSyncEventError),
}

/// Error returned when soft-deleting a folder fails.
#[derive(Debug, Error)]
pub enum DeleteFolderError {
    /// No active folder matched the given ID.
    #[error("folder {folder_id} not found")]
    NotFound {
        /// Missing folder ID.
        folder_id: FolderId,
    },
    /// Database operation failed.
    #[error("failed to delete folder")]
    Database(#[from] turso::Error),
    /// Failed to serialize or write the sync event.
    #[error("failed to record delete_folder sync event")]
    SyncEvent(#[source] AppendSyncEventError),
}

/// Error returned when reordering folders fails.
#[derive(Debug, Error)]
pub enum ReorderFoldersError {
    /// The input slice contained the same folder ID more than once.
    #[error("duplicate folder {folder_id} in reorder request")]
    DuplicateFolder {
        /// Duplicated folder ID.
        folder_id: FolderId,
    },
    /// No active folder matched the given ID.
    #[error("folder {folder_id} not found")]
    NotFound {
        /// Missing folder ID.
        folder_id: FolderId,
    },
    /// Database operation failed.
    #[error("failed to reorder folders")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
    /// Failed to serialize or write the sync event.
    #[error("failed to record reorder_folders sync event")]
    SyncEvent(#[source] AppendSyncEventError),
}

/// Error returned when listing or fetching folders fails.
#[derive(Debug, Error)]
pub enum ListFoldersError {
    /// Database query failed.
    #[error("failed to query folders")]
    Database(#[from] turso::Error),
    /// Row decoding failed.
    #[error(transparent)]
    Decode(#[from] RowDecodeError),
}

impl Store {
    /// Creates a new folder and appends a `create_folder` sync event in the same transaction.
    ///
    /// # Errors
    /// Returns [`CreateFolderError`] if a folder with the same name already exists or the
    /// database write fails.
    pub async fn create_folder(
        &self,
        name: FolderName,
        now: UnixMillis,
    ) -> Result<Folder, CreateFolderError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;

        let mut dup = tx
            .query(
                "SELECT 1 FROM folders WHERE name = ?1 AND deleted_at IS NULL LIMIT 1",
                [name.as_str()],
            )
            .await?;
        if dup.next().await?.is_some() {
            return Err(CreateFolderError::AlreadyExists {
                name: name.as_str().to_owned(),
            });
        }
        drop(dup);

        let mut max_order_rows = tx
            .query(
                "SELECT COALESCE(MAX(sort_order), -1) FROM folders WHERE deleted_at IS NULL",
                (),
            )
            .await?;
        let sort_order = max_order_rows
            .next()
            .await?
            .map(|row| rows::integer(&row, 0, "folders.sort_order"))
            .transpose()?
            .unwrap_or(-1)
            .saturating_add(1);
        drop(max_order_rows);

        let id = FolderId::new();
        let now_ms = now.as_millis();
        tx.execute(
            "INSERT INTO folders (id, name, sort_order, created_at, updated_at, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?4, NULL)",
            (id.to_string(), name.as_str(), sort_order, now_ms),
        )
        .await?;

        let hlc = self.next_hlc(now);
        let op = SyncOp::CreateFolder { name: name.clone() };
        append_sync_event(
            &tx,
            self.device_id,
            &hlc,
            SyncEntityType::Folder,
            &id.to_string(),
            &op,
        )
        .await
        .map_err(CreateFolderError::SyncEvent)?;

        tx.commit().await?;
        drop(conn);
        Ok(Folder {
            id,
            name,
            sort_order,
            created_at: now,
            updated_at: now,
        })
    }

    /// Renames an active folder and emits a `rename_folder` sync event in the same transaction.
    ///
    /// # Errors
    /// Returns [`RenameFolderError`] if the folder does not exist, another active folder already
    /// uses `name`, or the database write fails.
    pub async fn rename_folder(
        &self,
        folder_id: FolderId,
        name: FolderName,
        now: UnixMillis,
    ) -> Result<(), RenameFolderError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let folder_id_str = folder_id.to_string();

        let mut exists = tx
            .query(
                "SELECT 1 FROM folders WHERE id = ?1 AND deleted_at IS NULL LIMIT 1",
                [folder_id_str.as_str()],
            )
            .await?;
        if exists.next().await?.is_none() {
            return Err(RenameFolderError::NotFound { folder_id });
        }
        drop(exists);

        let mut dup = tx
            .query(
                "SELECT 1 FROM folders WHERE name = ?1 AND id != ?2 AND deleted_at IS NULL LIMIT 1",
                (name.as_str(), folder_id_str.as_str()),
            )
            .await?;
        if dup.next().await?.is_some() {
            return Err(RenameFolderError::AlreadyExists {
                name: name.as_str().to_owned(),
            });
        }
        drop(dup);

        tx.execute(
            "UPDATE folders SET name = ?1, updated_at = ?2 WHERE id = ?3",
            (name.as_str(), now.as_millis(), folder_id_str.as_str()),
        )
        .await?;

        let hlc = self.next_hlc(now);
        let op = SyncOp::RenameFolder { name };
        append_sync_event(
            &tx,
            self.device_id,
            &hlc,
            SyncEntityType::Folder,
            &folder_id_str,
            &op,
        )
        .await
        .map_err(RenameFolderError::SyncEvent)?;

        tx.commit().await?;
        drop(conn);
        Ok(())
    }

    /// Soft-deletes a folder, unassigns its member feeds, and emits a `delete_folder` sync event.
    ///
    /// # Errors
    /// Returns [`DeleteFolderError`] if the folder is missing or the database write fails.
    pub async fn delete_folder(
        &self,
        folder_id: FolderId,
        now: UnixMillis,
    ) -> Result<(), DeleteFolderError> {
        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let folder_id_str = folder_id.to_string();
        let now_ms = now.as_millis();

        let affected = tx
            .execute(
                "UPDATE folders SET deleted_at = ?1, updated_at = ?1 WHERE id = ?2 AND deleted_at IS NULL",
                (now_ms, folder_id_str.as_str()),
            )
            .await?;
        if affected == 0 {
            return Err(DeleteFolderError::NotFound { folder_id });
        }

        tx.execute(
            "UPDATE feeds SET folder_id = NULL, updated_at = ?1 WHERE folder_id = ?2 AND deleted_at IS NULL",
            (now_ms, folder_id_str.as_str()),
        )
        .await?;

        let hlc = self.next_hlc(now);
        append_sync_event(
            &tx,
            self.device_id,
            &hlc,
            SyncEntityType::Folder,
            &folder_id_str,
            &SyncOp::DeleteFolder,
        )
        .await
        .map_err(DeleteFolderError::SyncEvent)?;

        tx.commit().await?;
        drop(conn);
        Ok(())
    }

    /// Updates `sort_order` for the given active folders atomically and emits a
    /// `reorder_folders` sync event in the same transaction.
    ///
    /// Any active folders omitted from `folder_ids` are placed after them in their existing
    /// relative order so `sort_order` stays contiguous and never collides.
    ///
    /// # Errors
    /// Returns [`ReorderFoldersError`] if `folder_ids` contains duplicates, references a missing
    /// or deleted folder, or if the database read/write fails.
    pub async fn reorder_folders(
        &self,
        folder_ids: &[FolderId],
        now: UnixMillis,
    ) -> Result<(), ReorderFoldersError> {
        let mut seen = HashSet::with_capacity(folder_ids.len());
        if let Some(&folder_id) = folder_ids.iter().find(|&&id| !seen.insert(id)) {
            return Err(ReorderFoldersError::DuplicateFolder { folder_id });
        }
        if folder_ids.is_empty() {
            return Ok(());
        }

        let mut conn = self.conn.lock().await;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let now_ms = now.as_millis();

        for (idx, &folder_id) in folder_ids.iter().enumerate() {
            let sort_order = i64::try_from(idx).unwrap_or(i64::MAX);
            let folder_id_str = folder_id.to_string();
            let affected = tx
                .execute(
                    "UPDATE folders SET sort_order = ?1, updated_at = ?2 WHERE id = ?3 AND deleted_at IS NULL",
                    (sort_order, now_ms, folder_id_str.as_str()),
                )
                .await?;
            if affected == 0 {
                return Err(ReorderFoldersError::NotFound { folder_id });
            }
        }

        // Append any active folders omitted from the request in their existing relative order
        // so `sort_order` stays contiguous and requested folders never tie with omitted ones.
        let mut existing_rows = tx
            .query(
                "SELECT id FROM folders WHERE deleted_at IS NULL ORDER BY sort_order ASC, LOWER(name) ASC",
                (),
            )
            .await?;
        let mut trailing_ids = Vec::new();
        while let Some(row) = existing_rows.next().await? {
            let id = rows::parse_id::<FolderId>(&row, 0, "folders.id")?;
            if !seen.contains(&id) {
                trailing_ids.push(id);
            }
        }
        drop(existing_rows);

        for (offset, folder_id) in trailing_ids.into_iter().enumerate() {
            let sort_order =
                i64::try_from(folder_ids.len().saturating_add(offset)).unwrap_or(i64::MAX);
            tx.execute(
                "UPDATE folders SET sort_order = ?1, updated_at = ?2 WHERE id = ?3 AND deleted_at IS NULL",
                (sort_order, now_ms, folder_id.to_string()),
            )
            .await?;
        }

        let hlc = self.next_hlc(now);
        let op = SyncOp::ReorderFolders {
            folder_ids: folder_ids.to_vec(),
        };
        append_sync_event(
            &tx,
            self.device_id,
            &hlc,
            SyncEntityType::Folder,
            "folders",
            &op,
        )
        .await
        .map_err(ReorderFoldersError::SyncEvent)?;

        tx.commit().await?;
        drop(conn);
        Ok(())
    }

    /// Lists all active folders ordered by `sort_order` then name.
    ///
    /// # Errors
    /// Returns [`ListFoldersError`] if querying or decoding fails.
    pub async fn list_folders(&self) -> Result<Vec<Folder>, ListFoldersError> {
        let conn = self.conn.lock().await;
        let sql = format!(
            "SELECT {} FROM folders WHERE deleted_at IS NULL ORDER BY sort_order ASC, LOWER(name) ASC",
            rows::FOLDER_COLUMNS
        );
        let mut results = conn.query(&sql, ()).await?;
        drop(conn);
        let mut folders = Vec::new();
        while let Some(row) = results.next().await? {
            folders.push(rows::decode_folder(&row)?);
        }
        Ok(folders)
    }

    /// Fetches a single active folder by ID.
    ///
    /// # Errors
    /// Returns [`ListFoldersError`] if querying or decoding fails.
    pub async fn folder(&self, folder_id: FolderId) -> Result<Option<Folder>, ListFoldersError> {
        let conn = self.conn.lock().await;
        let sql = format!(
            "SELECT {} FROM folders WHERE id = ?1 AND deleted_at IS NULL LIMIT 1",
            rows::FOLDER_COLUMNS
        );
        let mut results = conn.query(&sql, [folder_id.to_string()]).await?;
        drop(conn);
        results
            .next()
            .await?
            .map(|row| rows::decode_folder(&row).map_err(Into::into))
            .transpose()
    }
}
