//! SQLite persistence boundary for BotSitter.
//!
//! The store owns the database connection and schema bootstrap. It performs
//! no network access; the file path is supplied by the hosting process.

use std::path::Path;

use rusqlite::Connection;
use thiserror::Error;

/// Errors surfaced by the store boundary.
#[derive(Debug, Error)]
pub enum StoreError {
    /// SQLite reported an error.
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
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
             INSERT OR IGNORE INTO service_meta (key, value) VALUES ('schema_version', '1');",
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_is_created_and_readable() {
        let store = Store::open_in_memory().expect("in-memory store");
        assert_eq!(store.schema_version().expect("schema version"), "1");
        store.check().expect("health check");
    }

    #[test]
    fn file_store_reopens_with_the_same_schema() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("botsitter.sqlite");
        {
            let store = Store::open(&path).expect("open store");
            assert_eq!(store.schema_version().expect("schema version"), "1");
        }
        let reopened = Store::open(&path).expect("reopen store");
        assert_eq!(reopened.schema_version().expect("schema version"), "1");
    }
}
