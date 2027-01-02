//! SQLite persistence boundary for BotSitter.
//!
//! The store owns the database connection and schema bootstrap. It performs
//! no network access; the file path is supplied by the hosting process.
//!
//! Folder and topic writes execute in one SQLite transaction together with
//! their idempotency record and change-stream rows, so a failed write saves
//! nothing and a replay cannot duplicate a record or a change.

use std::path::Path;

use botsitter_core::{
    normalize_name, DeletedEntity, Folder, FolderList, Topic, EVERYTHING_TOPIC_ID,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use thiserror::Error;
use uuid::Uuid;

/// Errors surfaced by the store boundary.
#[derive(Debug, Error)]
pub enum StoreError {
    /// SQLite reported an error.
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// A referenced entity does not exist.
    #[error("not found: {0}")]
    NotFound(&'static str),
    /// The built-in `everything` topic cannot be renamed, moved or archived.
    #[error("the built-in everything topic is immutable")]
    BuiltinTopicImmutable,
    /// A supplied value failed a declared contract rule.
    #[error("validation failed for {field}: {message}")]
    ValidationFailed {
        /// Request field at fault.
        field: &'static str,
        /// Human-readable explanation.
        message: String,
    },
    /// The idempotency key already identified a different canonical request.
    #[error("idempotency key was already used with a different request")]
    IdempotencyKeyReused,
    /// A stored idempotency value could not be encoded as JSON.
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

/// The identifying context of one write.
#[derive(Debug, Clone)]
pub struct WriteMeta {
    /// Operation name; idempotency scope is the operation plus the key.
    pub operation: &'static str,
    /// Caller-supplied opaque key.
    pub idempotency_key: String,
    /// Canonical request used to detect key reuse with a different request.
    pub canonical_request: String,
    /// Transaction timestamp used for every row this write touches.
    pub occurred_at: String,
}

/// Outcome of a write: either the first execution or an idempotent replay.
#[derive(Debug)]
pub enum WriteOutcome<T> {
    /// The write executed and its typed result is returned.
    Done(T),
    /// The key replayed a stored first result; nothing was written.
    Replayed(serde_json::Value),
}

/// Owned SQLite connection for the service.
pub struct Store {
    connection: Connection,
}

impl Store {
    /// Open (or create) the SQLite database at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when SQLite cannot open the path or bootstrap the
    /// schema.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::from_connection(Connection::open(path)?)
    }

    /// Open an in-memory SQLite database.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when SQLite cannot open the in-memory database or
    /// bootstrap the schema.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(connection: Connection) -> Result<Self, StoreError> {
        connection.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS service_meta (
                 key TEXT PRIMARY KEY NOT NULL,
                 value TEXT NOT NULL
             );
             INSERT OR REPLACE INTO service_meta (key, value) VALUES ('schema_version', '2');
             CREATE TABLE IF NOT EXISTS folders (
                 id TEXT PRIMARY KEY NOT NULL,
                 name TEXT NOT NULL,
                 sort_order INTEGER NOT NULL UNIQUE,
                 created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS topics (
                 id TEXT PRIMARY KEY NOT NULL,
                 name TEXT NOT NULL,
                 folder_id TEXT NULL REFERENCES folders(id) ON DELETE SET NULL,
                 archived_at TEXT NULL,
                 created_at TEXT NOT NULL,
                 last_activity_at TEXT NOT NULL,
                 builtin INTEGER NOT NULL DEFAULT 0 CHECK (builtin IN (0, 1))
             );
             CREATE UNIQUE INDEX IF NOT EXISTS one_builtin_topic
                 ON topics (builtin) WHERE builtin = 1;
             CREATE TABLE IF NOT EXISTS idempotency_keys (
                 operation TEXT NOT NULL,
                 idempotency_key TEXT NOT NULL,
                 canonical_request TEXT NOT NULL,
                 response_json TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 PRIMARY KEY (operation, idempotency_key)
             );
             CREATE TABLE IF NOT EXISTS changes (
                 cursor INTEGER PRIMARY KEY AUTOINCREMENT,
                 entity_type TEXT NOT NULL,
                 action TEXT NOT NULL,
                 entity_id TEXT NOT NULL,
                 topic_id TEXT NULL,
                 task_id TEXT NULL,
                 author_kind TEXT NULL,
                 occurred_at TEXT NOT NULL
             );
             INSERT OR IGNORE INTO topics
                 (id, name, folder_id, archived_at, created_at, last_activity_at, builtin)
             VALUES
                 ('00000000-0000-0000-0000-000000000001', 'everything', NULL, NULL,
                  strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
                  strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), 1);",
        )?;
        Ok(Self { connection })
    }

    /// Current schema version recorded in the database.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the metadata row cannot be read.
    pub fn schema_version(&self) -> Result<String, StoreError> {
        let version = self.connection.query_row(
            "SELECT value FROM service_meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )?;
        Ok(version)
    }

    /// Fail unless the database answers a trivial query.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when SQLite cannot answer the health query.
    pub fn check(&self) -> Result<(), StoreError> {
        self.connection.query_row("SELECT 1", [], |_| Ok(()))?;
        Ok(())
    }

    /// Every folder, ordered by `order`, then `id`.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the rows cannot be read.
    pub fn folder_list(&self) -> Result<Vec<Folder>, StoreError> {
        let mut statement = self
            .connection
            .prepare("SELECT id, name, sort_order FROM folders ORDER BY sort_order ASC, id ASC")?;
        let rows = statement.query_map([], |row| {
            Ok(Folder {
                id: row.get(0)?,
                name: row.get(1)?,
                order: row.get(2)?,
            })
        })?;
        let mut folders = Vec::new();
        for folder in rows {
            folders.push(folder?);
        }
        Ok(folders)
    }

    /// Create one folder at the next order position.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] on invalid input, an idempotency conflict or a
    /// database failure.
    pub fn folder_create(
        &mut self,
        meta: WriteMeta,
        name: &str,
    ) -> Result<WriteOutcome<Folder>, StoreError> {
        let tx = self.connection.transaction()?;
        if let Some(replay) = replay(&tx, &meta)? {
            return Ok(WriteOutcome::Replayed(replay));
        }
        let name = normalize_name(name).map_err(|message| StoreError::ValidationFailed {
            field: "name",
            message,
        })?;
        let order: i64 = tx.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM folders",
            [],
            |row| row.get(0),
        )?;
        let folder = Folder {
            id: Uuid::new_v4().to_string(),
            name,
            order,
        };
        tx.execute(
            "INSERT INTO folders (id, name, sort_order, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                folder.id.as_str(),
                folder.name.as_str(),
                folder.order,
                meta.occurred_at.as_str()
            ],
        )?;
        record_change(
            &tx,
            "folder",
            "created",
            &folder.id,
            None,
            &meta.occurred_at,
        )?;
        record_replay(&tx, &meta, &folder)?;
        tx.commit()?;
        Ok(WriteOutcome::Done(folder))
    }

    /// Rename one folder.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the folder is missing, the name is invalid,
    /// the key conflicts or the database fails.
    pub fn folder_rename(
        &mut self,
        meta: WriteMeta,
        folder_id: &str,
        name: &str,
    ) -> Result<WriteOutcome<Folder>, StoreError> {
        let tx = self.connection.transaction()?;
        if let Some(replay) = replay(&tx, &meta)? {
            return Ok(WriteOutcome::Replayed(replay));
        }
        let name = normalize_name(name).map_err(|message| StoreError::ValidationFailed {
            field: "name",
            message,
        })?;
        let current: Option<(String, String, i64)> = tx
            .query_row(
                "SELECT id, name, sort_order FROM folders WHERE id = ?1",
                params![folder_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((id, previous_name, order)) = current else {
            return Err(StoreError::NotFound("folder"));
        };
        if previous_name != name {
            tx.execute(
                "UPDATE folders SET name = ?1 WHERE id = ?2",
                params![name.as_str(), id.as_str()],
            )?;
            record_change(&tx, "folder", "updated", &id, None, &meta.occurred_at)?;
        }
        let folder = Folder { id, name, order };
        record_replay(&tx, &meta, &folder)?;
        tx.commit()?;
        Ok(WriteOutcome::Done(folder))
    }

    /// Reorder the whole folder list; `folder_ids` must be exactly the
    /// existing ids in the new display order.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the array is not an exact permutation, the
    /// key conflicts or the database fails.
    pub fn folder_reorder(
        &mut self,
        meta: WriteMeta,
        folder_ids: &[String],
    ) -> Result<WriteOutcome<FolderList>, StoreError> {
        let tx = self.connection.transaction()?;
        if let Some(replay) = replay(&tx, &meta)? {
            return Ok(WriteOutcome::Replayed(replay));
        }
        let mut existing = Vec::new();
        {
            let mut statement =
                tx.prepare("SELECT id, sort_order FROM folders ORDER BY sort_order")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                existing.push(row?);
            }
        }
        let requested: std::collections::BTreeSet<&str> =
            folder_ids.iter().map(String::as_str).collect();
        let known: std::collections::BTreeSet<&str> =
            existing.iter().map(|(id, _)| id.as_str()).collect();
        if requested.len() != folder_ids.len()
            || folder_ids.len() != existing.len()
            || requested != known
        {
            return Err(StoreError::ValidationFailed {
                field: "folder_ids",
                message: "folder_ids must be exactly the existing folder ids, each once".to_owned(),
            });
        }
        let previous: std::collections::BTreeMap<&str, i64> = existing
            .iter()
            .map(|(id, order)| (id.as_str(), *order))
            .collect();
        // Move every row to a unique negative order first so the UNIQUE
        // constraint cannot fire while the permutation is applied.
        for (index, (id, _)) in existing.iter().enumerate() {
            let temporary = -(i64::try_from(index).unwrap_or(i64::MAX)) - 1;
            tx.execute(
                "UPDATE folders SET sort_order = ?1 WHERE id = ?2",
                params![temporary, id.as_str()],
            )?;
        }
        let mut folders = Vec::with_capacity(folder_ids.len());
        for (index, id) in folder_ids.iter().enumerate() {
            let order = i64::try_from(index).unwrap_or(i64::MAX);
            tx.execute(
                "UPDATE folders SET sort_order = ?1 WHERE id = ?2",
                params![order, id.as_str()],
            )?;
            let name: String = tx.query_row(
                "SELECT name FROM folders WHERE id = ?1",
                params![id.as_str()],
                |row| row.get(0),
            )?;
            if previous.get(id.as_str()).copied() != Some(order) {
                record_change(&tx, "folder", "updated", id, None, &meta.occurred_at)?;
            }
            folders.push(Folder {
                id: id.clone(),
                name,
                order,
            });
        }
        folders.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
        let list = FolderList { folders };
        record_replay(&tx, &meta, &list)?;
        tx.commit()?;
        Ok(WriteOutcome::Done(list))
    }

    /// Delete one folder; its topics stay and become unfiled.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the folder is missing, the key conflicts or
    /// the database fails.
    pub fn folder_delete(
        &mut self,
        meta: WriteMeta,
        folder_id: &str,
    ) -> Result<WriteOutcome<DeletedEntity>, StoreError> {
        let tx = self.connection.transaction()?;
        if let Some(replay) = replay(&tx, &meta)? {
            return Ok(WriteOutcome::Replayed(replay));
        }
        let exists: Option<String> = tx
            .query_row(
                "SELECT id FROM folders WHERE id = ?1",
                params![folder_id],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(StoreError::NotFound("folder"));
        }
        let mut affected = Vec::new();
        {
            let mut statement =
                tx.prepare("SELECT id FROM topics WHERE folder_id = ?1 ORDER BY id")?;
            let rows = statement.query_map(params![folder_id], |row| row.get::<_, String>(0))?;
            for row in rows {
                affected.push(row?);
            }
        }
        tx.execute(
            "UPDATE topics SET folder_id = NULL WHERE folder_id = ?1",
            params![folder_id],
        )?;
        tx.execute("DELETE FROM folders WHERE id = ?1", params![folder_id])?;
        record_change(&tx, "folder", "deleted", folder_id, None, &meta.occurred_at)?;
        for topic_id in &affected {
            record_change(
                &tx,
                "topic",
                "updated",
                topic_id,
                Some(topic_id.as_str()),
                &meta.occurred_at,
            )?;
        }
        let deleted = DeletedEntity {
            id: folder_id.to_owned(),
        };
        record_replay(&tx, &meta, &deleted)?;
        tx.commit()?;
        Ok(WriteOutcome::Done(deleted))
    }

    /// Read every topic visible under `include_archived`.
    ///
    /// `everything` always appears first; the remaining topics are ordered by
    /// `last_activity_at` descending, then `id`.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the rows cannot be read.
    pub fn topic_list(&self, include_archived: bool) -> Result<Vec<Topic>, StoreError> {
        let derived = derived_everything_activity(&self.connection)?;
        let mut topics = read_topics(&self.connection)?;
        for topic in &mut topics {
            if topic.id == EVERYTHING_TOPIC_ID {
                topic.last_activity_at =
                    derived.clone().unwrap_or_else(|| topic.created_at.clone());
            }
        }
        if !include_archived {
            topics.retain(|topic| topic.archived_at.is_none());
        }
        sort_topics(&mut topics);
        Ok(topics)
    }

    /// Read one topic by id.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotFound`] when the topic does not exist.
    pub fn topic_get(&self, topic_id: &str) -> Result<Topic, StoreError> {
        let mut topic =
            read_topic(&self.connection, topic_id)?.ok_or(StoreError::NotFound("topic"))?;
        if topic.id == EVERYTHING_TOPIC_ID {
            topic.last_activity_at = derived_everything_activity(&self.connection)?
                .unwrap_or_else(|| topic.created_at.clone());
        }
        Ok(topic)
    }

    /// Create a topic, optionally filed in an existing folder.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the name is invalid, the folder is missing,
    /// the key conflicts or the database fails.
    pub fn topic_create(
        &mut self,
        meta: WriteMeta,
        name: &str,
        folder_id: Option<String>,
    ) -> Result<WriteOutcome<Topic>, StoreError> {
        let tx = self.connection.transaction()?;
        if let Some(replay) = replay(&tx, &meta)? {
            return Ok(WriteOutcome::Replayed(replay));
        }
        let name = normalize_name(name).map_err(|message| StoreError::ValidationFailed {
            field: "name",
            message,
        })?;
        if let Some(folder_id) = &folder_id {
            require_folder(&tx, folder_id)?;
        }
        let topic = Topic {
            id: Uuid::new_v4().to_string(),
            name,
            folder_id,
            archived_at: None,
            created_at: meta.occurred_at.clone(),
            last_activity_at: meta.occurred_at.clone(),
        };
        tx.execute(
            "INSERT INTO topics
                 (id, name, folder_id, archived_at, created_at, last_activity_at, builtin)
             VALUES (?1, ?2, ?3, NULL, ?4, ?5, 0)",
            params![
                topic.id.as_str(),
                topic.name.as_str(),
                topic.folder_id.as_deref(),
                topic.created_at.as_str(),
                topic.last_activity_at.as_str()
            ],
        )?;
        record_change(
            &tx,
            "topic",
            "created",
            &topic.id,
            Some(topic.id.as_str()),
            &meta.occurred_at,
        )?;
        record_replay(&tx, &meta, &topic)?;
        tx.commit()?;
        Ok(WriteOutcome::Done(topic))
    }

    /// Rename one topic.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the topic is missing or built-in, the name
    /// is invalid, the key conflicts or the database fails.
    pub fn topic_rename(
        &mut self,
        meta: WriteMeta,
        topic_id: &str,
        name: &str,
    ) -> Result<WriteOutcome<Topic>, StoreError> {
        let tx = self.connection.transaction()?;
        if let Some(replay) = replay(&tx, &meta)? {
            return Ok(WriteOutcome::Replayed(replay));
        }
        if topic_id == EVERYTHING_TOPIC_ID {
            return Err(StoreError::BuiltinTopicImmutable);
        }
        let mut topic = require_topic(&tx, topic_id)?;
        let name = normalize_name(name).map_err(|message| StoreError::ValidationFailed {
            field: "name",
            message,
        })?;
        if topic.name != name {
            tx.execute(
                "UPDATE topics SET name = ?1 WHERE id = ?2",
                params![name.as_str(), topic_id],
            )?;
            record_change(
                &tx,
                "topic",
                "updated",
                topic_id,
                Some(topic_id),
                &meta.occurred_at,
            )?;
            topic.name = name;
        }
        record_replay(&tx, &meta, &topic)?;
        tx.commit()?;
        Ok(WriteOutcome::Done(topic))
    }

    /// File a topic in a folder, or unfile it with `None`.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the topic or folder is missing, the topic is
    /// built-in, the key conflicts or the database fails.
    pub fn topic_move(
        &mut self,
        meta: WriteMeta,
        topic_id: &str,
        folder_id: Option<String>,
    ) -> Result<WriteOutcome<Topic>, StoreError> {
        let tx = self.connection.transaction()?;
        if let Some(replay) = replay(&tx, &meta)? {
            return Ok(WriteOutcome::Replayed(replay));
        }
        if topic_id == EVERYTHING_TOPIC_ID {
            return Err(StoreError::BuiltinTopicImmutable);
        }
        let mut topic = require_topic(&tx, topic_id)?;
        if let Some(folder_id) = &folder_id {
            require_folder(&tx, folder_id)?;
        }
        if topic.folder_id != folder_id {
            tx.execute(
                "UPDATE topics SET folder_id = ?1 WHERE id = ?2",
                params![folder_id.as_deref(), topic_id],
            )?;
            record_change(
                &tx,
                "topic",
                "updated",
                topic_id,
                Some(topic_id),
                &meta.occurred_at,
            )?;
            topic.folder_id = folder_id;
        }
        record_replay(&tx, &meta, &topic)?;
        tx.commit()?;
        Ok(WriteOutcome::Done(topic))
    }

    /// Set or clear one topic's archive flag.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the topic is missing or built-in, the key
    /// conflicts or the database fails.
    pub fn topic_archive(
        &mut self,
        meta: WriteMeta,
        topic_id: &str,
        archived: bool,
    ) -> Result<WriteOutcome<Topic>, StoreError> {
        let tx = self.connection.transaction()?;
        if let Some(replay) = replay(&tx, &meta)? {
            return Ok(WriteOutcome::Replayed(replay));
        }
        if topic_id == EVERYTHING_TOPIC_ID {
            return Err(StoreError::BuiltinTopicImmutable);
        }
        let mut topic = require_topic(&tx, topic_id)?;
        let target = if archived {
            Some(meta.occurred_at.clone())
        } else {
            None
        };
        if topic.archived_at != target {
            tx.execute(
                "UPDATE topics SET archived_at = ?1 WHERE id = ?2",
                params![target.as_deref(), topic_id],
            )?;
            record_change(
                &tx,
                "topic",
                "updated",
                topic_id,
                Some(topic_id),
                &meta.occurred_at,
            )?;
            topic.archived_at = target;
        }
        record_replay(&tx, &meta, &topic)?;
        tx.commit()?;
        Ok(WriteOutcome::Done(topic))
    }
}

fn read_topics(connection: &Connection) -> Result<Vec<Topic>, StoreError> {
    let mut statement = connection.prepare(
        "SELECT id, name, folder_id, archived_at, created_at, last_activity_at FROM topics",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(Topic {
            id: row.get(0)?,
            name: row.get(1)?,
            folder_id: row.get(2)?,
            archived_at: row.get(3)?,
            created_at: row.get(4)?,
            last_activity_at: row.get(5)?,
        })
    })?;
    let mut topics = Vec::new();
    for topic in rows {
        topics.push(topic?);
    }
    Ok(topics)
}

fn read_topic(connection: &Connection, topic_id: &str) -> Result<Option<Topic>, StoreError> {
    let topic = connection
        .query_row(
            "SELECT id, name, folder_id, archived_at, created_at, last_activity_at
             FROM topics WHERE id = ?1",
            params![topic_id],
            |row| {
                Ok(Topic {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    folder_id: row.get(2)?,
                    archived_at: row.get(3)?,
                    created_at: row.get(4)?,
                    last_activity_at: row.get(5)?,
                })
            },
        )
        .optional()?;
    Ok(topic)
}

fn require_topic(tx: &Transaction<'_>, topic_id: &str) -> Result<Topic, StoreError> {
    read_topic(tx, topic_id)?.ok_or(StoreError::NotFound("topic"))
}

fn require_folder(tx: &Transaction<'_>, folder_id: &str) -> Result<(), StoreError> {
    let exists: Option<String> = tx
        .query_row(
            "SELECT id FROM folders WHERE id = ?1",
            params![folder_id],
            |row| row.get(0),
        )
        .optional()?;
    exists.map(|_| ()).ok_or(StoreError::NotFound("folder"))
}

fn derived_everything_activity(connection: &Connection) -> Result<Option<String>, StoreError> {
    let newest = connection.query_row(
        "SELECT MAX(occurred_at) FROM changes WHERE topic_id IS NOT NULL",
        [],
        |row| row.get::<_, Option<String>>(0),
    )?;
    Ok(newest)
}

fn sort_topics(topics: &mut [Topic]) {
    topics.sort_by(|a, b| {
        let a_builtin = a.id == EVERYTHING_TOPIC_ID;
        let b_builtin = b.id == EVERYTHING_TOPIC_ID;
        b_builtin
            .cmp(&a_builtin)
            .then_with(|| b.last_activity_at.cmp(&a.last_activity_at))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn record_change(
    tx: &Transaction<'_>,
    entity_type: &str,
    action: &str,
    entity_id: &str,
    topic_id: Option<&str>,
    occurred_at: &str,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO changes
             (entity_type, action, entity_id, topic_id, task_id, author_kind, occurred_at)
         VALUES (?1, ?2, ?3, ?4, NULL, NULL, ?5)",
        params![entity_type, action, entity_id, topic_id, occurred_at],
    )?;
    Ok(())
}

fn replay(tx: &Transaction<'_>, meta: &WriteMeta) -> Result<Option<serde_json::Value>, StoreError> {
    let stored: Option<(String, String)> = tx
        .query_row(
            "SELECT canonical_request, response_json FROM idempotency_keys
             WHERE operation = ?1 AND idempotency_key = ?2",
            params![meta.operation, meta.idempotency_key.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match stored {
        Some((canonical_request, response)) if canonical_request == meta.canonical_request => {
            Ok(Some(serde_json::from_str(&response)?))
        }
        Some(_) => Err(StoreError::IdempotencyKeyReused),
        None => Ok(None),
    }
}

fn record_replay<T: serde::Serialize>(
    tx: &Transaction<'_>,
    meta: &WriteMeta,
    response: &T,
) -> Result<(), StoreError> {
    let response_json = serde_json::to_string(response)?;
    tx.execute(
        "INSERT INTO idempotency_keys
             (operation, idempotency_key, canonical_request, response_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            meta.operation,
            meta.idempotency_key.as_str(),
            meta.canonical_request.as_str(),
            response_json,
            meta.occurred_at.as_str()
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use botsitter_core::EVERYTHING_TOPIC_NAME;

    fn meta(operation: &'static str, key: &str, request: &str, at: &str) -> WriteMeta {
        WriteMeta {
            operation,
            idempotency_key: key.to_owned(),
            canonical_request: request.to_owned(),
            occurred_at: at.to_owned(),
        }
    }

    fn done<T>(outcome: WriteOutcome<T>) -> T {
        match outcome {
            WriteOutcome::Done(value) => value,
            WriteOutcome::Replayed(_) => panic!("expected a first execution, got a replay"),
        }
    }

    #[test]
    fn schema_is_created_and_readable() {
        let store = Store::open_in_memory().expect("in-memory store");
        assert_eq!(store.schema_version().expect("schema version"), "2");
        store.check().expect("health check");
    }

    #[test]
    fn everything_topic_exists_on_first_start() {
        let store = Store::open_in_memory().expect("in-memory store");
        let topics = store.topic_list(false).expect("topic list");
        assert_eq!(topics.len(), 1);
        assert_eq!(topics[0].id, EVERYTHING_TOPIC_ID);
        assert_eq!(topics[0].name, EVERYTHING_TOPIC_NAME);
        assert_eq!(topics[0].folder_id, None);
        assert_eq!(topics[0].archived_at, None);
        assert_eq!(
            topics[0].last_activity_at, topics[0].created_at,
            "no changes yet, so recency falls back to first start"
        );
    }

    #[test]
    fn folders_and_topics_round_trip_and_delete_unfiles() {
        let mut store = Store::open_in_memory().expect("in-memory store");
        let work = done(
            store
                .folder_create(
                    meta("folder_create", "k1", "r1", "2027-01-01T00:00:01.000Z"),
                    "Work",
                )
                .expect("create folder"),
        );
        let topic = done(
            store
                .topic_create(
                    meta("topic_create", "k2", "r2", "2027-01-01T00:00:02.000Z"),
                    "Planning",
                    Some(work.id.clone()),
                )
                .expect("create topic"),
        );
        assert_eq!(topic.folder_id.as_deref(), Some(work.id.as_str()));
        assert_eq!(
            store.topic_list(false).expect("topics").len(),
            2,
            "everything plus the created topic"
        );
        done(
            store
                .folder_delete(
                    meta("folder_delete", "k3", "r3", "2027-01-01T00:00:03.000Z"),
                    &work.id,
                )
                .expect("delete folder"),
        );
        assert!(store.folder_list().expect("folders").is_empty());
        let reloaded = store.topic_get(&topic.id).expect("topic");
        assert_eq!(reloaded.folder_id, None, "topics stay and become unfiled");
    }

    #[test]
    fn everything_is_immutable_and_sorts_first() {
        let mut store = Store::open_in_memory().expect("in-memory store");
        let folder = done(
            store
                .folder_create(
                    meta("folder_create", "k1", "r1", "2027-01-01T00:00:01.000Z"),
                    "F",
                )
                .expect("folder"),
        );
        assert!(matches!(
            store.topic_rename(
                meta("topic_rename", "k2", "r2", "2027-01-01T00:00:02.000Z"),
                EVERYTHING_TOPIC_ID,
                "nope"
            ),
            Err(StoreError::BuiltinTopicImmutable)
        ));
        assert!(matches!(
            store.topic_move(
                meta("topic_move", "k3", "r3", "2027-01-01T00:00:03.000Z"),
                EVERYTHING_TOPIC_ID,
                Some(folder.id)
            ),
            Err(StoreError::BuiltinTopicImmutable)
        ));
        assert!(matches!(
            store.topic_archive(
                meta("topic_archive", "k4", "r4", "2027-01-01T00:00:04.000Z"),
                EVERYTHING_TOPIC_ID,
                true
            ),
            Err(StoreError::BuiltinTopicImmutable)
        ));
        let topics = store.topic_list(false).expect("topics");
        assert_eq!(topics[0].id, EVERYTHING_TOPIC_ID);
    }

    #[test]
    fn topic_list_orders_by_recency_and_hides_archived() {
        let mut store = Store::open_in_memory().expect("in-memory store");
        let older = done(
            store
                .topic_create(
                    meta("topic_create", "k1", "r1", "2027-01-01T00:00:01.000Z"),
                    "Older",
                    None,
                )
                .expect("older"),
        );
        let newer = done(
            store
                .topic_create(
                    meta("topic_create", "k2", "r2", "2027-01-01T00:00:02.000Z"),
                    "Newer",
                    None,
                )
                .expect("newer"),
        );
        let topics = store.topic_list(false).expect("topics");
        assert_eq!(
            topics
                .iter()
                .map(|topic| topic.name.as_str())
                .collect::<Vec<_>>(),
            vec!["everything", "Newer", "Older"]
        );
        done(
            store
                .topic_archive(
                    meta("topic_archive", "k3", "r3", "2027-01-01T00:00:03.000Z"),
                    &older.id,
                    true,
                )
                .expect("archive"),
        );
        let visible = store.topic_list(false).expect("visible");
        assert!(visible.iter().all(|topic| topic.id != older.id));
        let all = store.topic_list(true).expect("all");
        assert!(all.iter().any(|topic| topic.id == older.id));
        assert_eq!(
            all.iter()
                .find(|topic| topic.id == newer.id)
                .expect("newer")
                .last_activity_at,
            "2027-01-01T00:00:02.000Z"
        );
    }

    #[test]
    fn everything_recency_derives_from_the_newest_topic_change() {
        let mut store = Store::open_in_memory().expect("in-memory store");
        done(
            store
                .topic_create(
                    meta("topic_create", "k1", "r1", "2027-01-01T00:00:05.000Z"),
                    "Topic",
                    None,
                )
                .expect("topic"),
        );
        let everything = store.topic_get(EVERYTHING_TOPIC_ID).expect("everything");
        assert_eq!(everything.last_activity_at, "2027-01-01T00:00:05.000Z");
    }

    #[test]
    fn idempotent_replay_returns_the_first_result_and_reuse_is_rejected() {
        let mut store = Store::open_in_memory().expect("in-memory store");
        let first = done(
            store
                .folder_create(
                    meta(
                        "folder_create",
                        "same",
                        "request-1",
                        "2027-01-01T00:00:01.000Z",
                    ),
                    "Work",
                )
                .expect("first"),
        );
        let replay = store
            .folder_create(
                meta(
                    "folder_create",
                    "same",
                    "request-1",
                    "2027-01-01T00:00:02.000Z",
                ),
                "Work",
            )
            .expect("replay");
        match replay {
            WriteOutcome::Replayed(value) => {
                assert_eq!(value["id"].as_str(), Some(first.id.as_str()));
            }
            WriteOutcome::Done(_) => panic!("expected replay"),
        }
        assert_eq!(store.folder_list().expect("folders").len(), 1);
        assert!(matches!(
            store.folder_create(
                meta(
                    "folder_create",
                    "same",
                    "different",
                    "2027-01-01T00:00:03.000Z"
                ),
                "Other"
            ),
            Err(StoreError::IdempotencyKeyReused)
        ));
        assert_eq!(store.folder_list().expect("folders").len(), 1);
    }

    #[test]
    fn reorder_requires_exactly_the_existing_folders() {
        let mut store = Store::open_in_memory().expect("in-memory store");
        let a = done(
            store
                .folder_create(
                    meta("folder_create", "k1", "r1", "2027-01-01T00:00:01.000Z"),
                    "A",
                )
                .expect("a"),
        );
        let b = done(
            store
                .folder_create(
                    meta("folder_create", "k2", "r2", "2027-01-01T00:00:02.000Z"),
                    "B",
                )
                .expect("b"),
        );
        let reordered = done(
            store
                .folder_reorder(
                    meta("folder_reorder", "k3", "r3", "2027-01-01T00:00:03.000Z"),
                    &[b.id.clone(), a.id.clone()],
                )
                .expect("reorder"),
        );
        assert_eq!(reordered.folders[0].id, b.id);
        assert_eq!(reordered.folders[0].order, 0);
        assert!(matches!(
            store.folder_reorder(
                meta("folder_reorder", "k4", "r4", "2027-01-01T00:00:04.000Z"),
                std::slice::from_ref(&a.id)
            ),
            Err(StoreError::ValidationFailed {
                field: "folder_ids",
                ..
            })
        ));
        assert_eq!(store.folder_list().expect("folders").len(), 2);
    }

    #[test]
    fn file_store_reopens_with_the_same_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("botsitter.sqlite");
        let topic_id;
        {
            let mut store = Store::open(&path).expect("open store");
            let folder = done(
                store
                    .folder_create(
                        meta("folder_create", "k1", "r1", "2027-01-01T00:00:01.000Z"),
                        "Work",
                    )
                    .expect("folder"),
            );
            let topic = done(
                store
                    .topic_create(
                        meta("topic_create", "k2", "r2", "2027-01-01T00:00:02.000Z"),
                        "Topic",
                        Some(folder.id),
                    )
                    .expect("topic"),
            );
            topic_id = topic.id;
        }
        let reopened = Store::open(&path).expect("reopen store");
        assert_eq!(reopened.schema_version().expect("schema version"), "2");
        assert_eq!(reopened.folder_list().expect("folders").len(), 1);
        let topic = reopened.topic_get(&topic_id).expect("topic");
        assert_eq!(topic.name, "Topic");
        assert_eq!(reopened.topic_list(false).expect("topics").len(), 2);
    }
}
