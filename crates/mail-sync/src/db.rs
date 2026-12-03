//! Opening the cache and keeping its schema moving forward.

use crate::error::StorageError;
use crate::migrations::{Migration, CURRENT, MIGRATIONS};
use chrono::Utc;
use rusqlite::{params, Connection};
use std::path::{Path, PathBuf};

const BUSY_TIMEOUT_MS: i64 = 5000;

/// The SQLite cache. One handle, one file, one account-independent schema.
pub struct Db {
    conn: Connection,
    path: Option<PathBuf>,
}

impl Db {
    /// Opens (creating if absent) a file cache, then sets and checks the three
    /// required pragmas and applies the missing migrations.
    pub fn open(path: &Path) -> Result<Db, StorageError> {
        let conn = Connection::open(path)?;
        let mut db = Db {
            conn,
            path: Some(path.to_path_buf()),
        };
        db.begin_connection(true)?;
        db.migrate()?;
        Ok(db)
    }

    /// Ephemeral cache for tests. `journal_mode` stays `memory` because an
    /// in-memory database cannot be WAL, so the WAL check is skipped here.
    pub fn open_in_memory() -> Result<Db, StorageError> {
        let conn = Connection::open_in_memory()?;
        let mut db = Db { conn, path: None };
        db.begin_connection(false)?;
        db.migrate()?;
        Ok(db)
    }

    fn begin_connection(&mut self, expect_wal: bool) -> Result<(), StorageError> {
        self.conn.execute_batch(&format!(
            "PRAGMA busy_timeout = {BUSY_TIMEOUT_MS};PRAGMA foreign_keys = ON;"
        ))?;
        if expect_wal {
            self.conn.execute_batch("PRAGMA journal_mode = WAL;")?;
        }
        let busy = self.busy_timeout_ms()?;
        if busy != BUSY_TIMEOUT_MS {
            return Err(StorageError::BusyTimeout(busy));
        }
        if !self.foreign_keys_enabled()? {
            return Err(StorageError::ForeignKeysOff);
        }
        let mode = self.journal_mode()?;
        if expect_wal && !mode.eq_ignore_ascii_case("wal") {
            return Err(StorageError::JournalMode(mode));
        }
        Ok(())
    }

    /// Applies migrations newer than the ones already recorded. Never runs a
    /// migration twice, and never runs an older one over a newer schema.
    fn migrate(&mut self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at_ms INTEGER NOT NULL
            );",
        )?;
        let applied = self.migration_versions()?;
        let highest = applied.iter().copied().max().unwrap_or(0);
        if highest > CURRENT {
            return Err(StorageError::TooNew {
                found: highest,
                supported: CURRENT,
            });
        }
        for version in &applied {
            if !MIGRATIONS.iter().any(|m| m.version == *version) {
                return Err(StorageError::UnknownMigration(*version));
            }
        }
        for migration in MIGRATIONS {
            if applied.contains(&migration.version) {
                continue;
            }
            apply(migration, &mut self.conn)?;
        }
        self.conn
            .execute(&format!("PRAGMA user_version = {CURRENT}"), params![])?;
        Ok(())
    }

    fn apply_pragma_i64(&self, pragma: &str) -> Result<i64, StorageError> {
        let sql = format!("PRAGMA {pragma}");
        Ok(self.conn.query_row(&sql, params![], |row| row.get(0))?)
    }

    pub fn busy_timeout_ms(&self) -> Result<i64, StorageError> {
        self.apply_pragma_i64("busy_timeout")
    }

    pub fn foreign_keys_enabled(&self) -> Result<bool, StorageError> {
        Ok(self.apply_pragma_i64("foreign_keys")? != 0)
    }

    pub fn journal_mode(&self) -> Result<String, StorageError> {
        Ok(self
            .conn
            .query_row("PRAGMA journal_mode", params![], |row| row.get(0))?)
    }

    /// Applied migration versions, ascending.
    pub fn migration_versions(&self) -> Result<Vec<u32>, StorageError> {
        let mut stmt = self
            .conn
            .prepare("SELECT version FROM schema_migrations ORDER BY version")?;
        let rows = stmt.query_map(params![], |row| row.get::<_, i64>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row? as u32);
        }
        Ok(out)
    }

    pub fn schema_version(&self) -> Result<u32, StorageError> {
        Ok(self.migration_versions()?.last().copied().unwrap_or(0))
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Read access for the crates that sit on this cache (search, outbox, CLI).
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Write access for the crates that sit on this cache. Every cache
    /// invariant that this crate owns is reachable through the `Db` methods;
    /// this handle exists so another contract can join a transaction on the
    /// same connection rather than opening the file twice.
    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }
}

fn apply(migration: &Migration, conn: &mut Connection) -> Result<(), StorageError> {
    let version = migration.version;
    let applied_at = Utc::now().timestamp_millis();
    let tx = conn.transaction()?;
    tx.execute_batch(migration.sql)?;
    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![version, applied_at],
    )?;
    // Dropping the guard without committing is the rollback, so a migration
    // that fails halfway records nothing.
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn temp_path(name: &str) -> PathBuf {
        crate::testkit::temp_path(name)
    }

    #[test]
    fn opening_sets_wal_foreign_keys_and_the_busy_timeout() {
        let path = temp_path("pragmas");
        {
            let db = Db::open(&path).expect("open");
            assert_eq!(db.journal_mode().unwrap().to_lowercase(), "wal");
            assert!(db.foreign_keys_enabled().unwrap());
            assert_eq!(db.busy_timeout_ms().unwrap(), BUSY_TIMEOUT_MS);
        }
        crate::testkit::remove_db(&path);
    }

    #[test]
    fn foreign_keys_are_enforced_not_only_announced() {
        let path = temp_path("foreign-keys");
        {
            let mut db = Db::open(&path).expect("open");
            let err = db
                .connection_mut()
                .execute(
                    "INSERT INTO folders (account_id, remote_id, name, kind, unread)
                     VALUES ('ghost', 'INBOX', 'Inbox', 'inbox', 0)",
                    params![],
                )
                .expect_err("an unregistered account must not take a folder row");
            assert!(err.to_string().contains("FOREIGN KEY"), "{err}");
        }
        crate::testkit::remove_db(&path);
    }

    #[test]
    fn migrations_apply_once_and_are_recorded_in_order() {
        let path = temp_path("migrations");
        {
            let db = Db::open(&path).expect("open");
            let versions = db.migration_versions().unwrap();
            assert_eq!(versions, (1..=CURRENT).collect::<Vec<u32>>());
            assert_eq!(db.schema_version().unwrap(), CURRENT);
        }
        {
            let db = Db::open(&path).expect("second open");
            assert_eq!(
                db.migration_versions().unwrap(),
                (1..=CURRENT).collect::<Vec<u32>>(),
                "a second open must not re-record a migration"
            );
        }
        crate::testkit::remove_db(&path);
    }

    #[test]
    fn a_schema_from_the_future_is_refused_rather_than_downgraded() {
        let path = temp_path("forward-only");
        {
            let db = Db::open(&path).expect("open");
            db.connection()
                .execute(
                    "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
                    params![CURRENT + 3, 0],
                )
                .expect("record a newer migration");
        }
        let err = Db::open(&path).expect_err("opening must refuse to go backwards");
        assert!(
            matches!(err, StorageError::TooNew { found, supported }
                if found == CURRENT + 3 && supported == CURRENT),
            "{err}"
        );
        assert!(Path::new(&path).exists());
        crate::testkit::remove_db(&path);
    }
}
