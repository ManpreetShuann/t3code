//! The persisted store the chat engine sits on: the original server's
//! `statev2.sqlite`, its migration ledger and its pragmas.
//!
//! The original applies 126 Effect migrations in order (`persistence/
//! Migrations.ts`). Replaying those one by one from Rust would mean porting
//! data migrations that only matter to a database the original already wrote,
//! so instead [`SCHEMA`] holds the schema those migrations leave behind,
//! captured from a database the original built. The capture is generated:
//!
//! ```text
//! node --experimental-strip-types --no-warnings \
//!   native/rust-rewrite/tools/orchestration-capture-schema.mjs \
//!   native/rust-rewrite/server/src/services/orchestration
//! ```
//!
//! An existing database is opened as it stands, never migrated: the original
//! build owns its schema history, and a server that migrated behind it would
//! change the schema the other process runs on (`Sqlite.ts`
//! `ServerOwnsDatabaseError`).

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

/// The schema of a fresh database, statement per statement, in the order the
/// original's migrations create the objects.
const SCHEMA: &str = include_str!("schema.sql");

/// The migration ledger rows a fresh database records, as `id\tname`.
const MIGRATIONS: &str = include_str!("migrations.tsv");

/// `ServerConfig.dbPath`: the original keeps one database per state directory.
pub const DATABASE_FILE: &str = "statev2.sqlite";

/// `WAL_SIZE_LIMIT_BYTES` of the original `Sqlite.ts`.
const WAL_SIZE_LIMIT_BYTES: i64 = 128 * 1024 * 1024;

/// The highest migration this build knows, the original's
/// `BUILD_MIGRATION_HEAD`.
pub fn build_migration_head() -> i64 {
    manifest().last().map_or(0, |(id, _)| *id)
}

/// `migrationManifest`: every migration this build knows, in order.
pub fn manifest() -> Vec<(i64, String)> {
    MIGRATIONS
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| {
            let (id, name) = line.split_once('\t')?;
            Some((id.trim().parse().ok()?, name.trim().to_owned()))
        })
        .collect()
}

/// Why a store could not be opened or read.
#[derive(Debug)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self(error.to_string())
    }
}

pub type Stored<T> = Result<T, StoreError>;

/// One connection to a state directory's database.
pub struct Store {
    connection: Connection,
    path: PathBuf,
}

impl Store {
    /// Opens `<state_dir>/statev2.sqlite`, creating it with the original's
    /// schema when it is not there yet.
    pub fn open(state_dir: &Path) -> Stored<Self> {
        Self::open_path(&state_dir.join(DATABASE_FILE))
    }

    pub fn open_path(path: &Path) -> Stored<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| StoreError(format!("could not create {parent:?}: {error}")))?;
        }
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI,
        )
        .map_err(|error| damaged_or(path, error))?;
        let store = Self {
            connection,
            path: path.to_path_buf(),
        };
        store.prepare()?;
        Ok(store)
    }

    /// Wrap the already-validated, read-only connection to an opted-in
    /// retained scratch store. Do not run ordinary creation or preparation.
    #[cfg(unix)]
    pub(crate) fn from_retained_readonly(connection: Connection, path: PathBuf) -> Stored<Self> {
        if !connection.is_readonly(rusqlite::MAIN_DB).unwrap_or(false) {
            return Err(StoreError(
                "retained ACP scratch database unavailable".into(),
            ));
        }
        Ok(Self { connection, path })
    }

    /// Opens an in-memory database with the same schema, for tests.
    pub fn open_memory() -> Stored<Self> {
        let store = Self {
            connection: Connection::open_in_memory()?,
            path: PathBuf::from(":memory:"),
        };
        store.prepare()?;
        Ok(store)
    }

    /// The pragmas and the fresh-database schema, in the original's order
    /// (`Sqlite.ts` `makeLayerSetup`).
    fn prepare(&self) -> Stored<()> {
        let sql = &self.connection;
        sql.pragma_update(None, "busy_timeout", 5000)?;
        sql.pragma_update(None, "foreign_keys", "ON")?;
        let tables: i64 = sql.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table'",
            [],
            |row| row.get(0),
        )?;
        let fresh = tables == 0;
        if fresh {
            // An existing database needs the original's offline VACUUM to gain
            // the pointer maps this mode wants, so only a new one sets it.
            sql.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
        }
        if self.path != Path::new(":memory:") {
            sql.pragma_update(None, "journal_mode", "WAL")?;
        }
        sql.pragma_update(None, "synchronous", "NORMAL")?;
        sql.pragma_update(None, "checkpoint_fullfsync", "ON")?;
        sql.pragma_update(None, "temp_store", "MEMORY")?;
        sql.pragma_update(None, "journal_size_limit", WAL_SIZE_LIMIT_BYTES)?;
        if fresh {
            self.create_schema()?;
        }
        Ok(())
    }

    fn create_schema(&self) -> Stored<()> {
        let transaction = self.connection.unchecked_transaction()?;
        for statement in SCHEMA
            .split("\n--;\n")
            .map(str::trim)
            // The file opens with a comment, which belongs to the first
            // statement's batch and is not a statement of its own.
            .filter(|statement| !statement.is_empty())
        {
            self.connection.execute_batch(statement).map_err(|error| {
                let head: String = statement.chars().take(80).collect();
                StoreError(format!("could not apply `{head}`: {error}"))
            })?;
        }
        {
            let mut insert = self.connection.prepare(
                "INSERT INTO effect_sql_migrations (migration_id, name) VALUES (?1, ?2)",
            )?;
            for (id, name) in manifest() {
                insert.execute(rusqlite::params![id, name])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// `recordedMigrations`: what the database records, in order.
    pub fn recorded_migrations(&self) -> Stored<Vec<(i64, String)>> {
        if !self.has_table("effect_sql_migrations")? {
            return Ok(vec![]);
        }
        let mut statement = self.connection.prepare(
            "SELECT migration_id, name FROM effect_sql_migrations ORDER BY migration_id",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// `databaseMigrationHead`: the highest migration the database holds once
    /// this build's startup migrations have run. A newer build may have
    /// recorded more than this build knows.
    pub fn migration_head(&self) -> Stored<i64> {
        let recorded = self.recorded_migrations()?;
        Ok(recorded
            .iter()
            .map(|(id, _)| *id)
            .chain([build_migration_head()])
            .max()
            .unwrap_or(0))
    }

    /// `skippedV2Migrations`: V2 schema migrations this database's history
    /// would skip, because the original migrator skips every id up to the
    /// highest recorded one whatever its name.
    pub fn skipped_v2_migrations(&self) -> Stored<Vec<String>> {
        /// `FIRST_V2_MIGRATION_ID`.
        const FIRST_V2: i64 = 55;
        let recorded = self.recorded_migrations()?;
        let latest = recorded.iter().map(|(id, _)| *id).max().unwrap_or(0);
        Ok(manifest()
            .into_iter()
            .filter(|(id, _)| (FIRST_V2..=latest).contains(id))
            .filter_map(|(id, name)| {
                let found = recorded
                    .iter()
                    .find(|(recorded_id, _)| *recorded_id == id)
                    .map(|(_, found)| found.as_str());
                (found != Some(name.as_str()))
                    .then(|| format!("{id}_{name} (recorded: {})", found.unwrap_or("nothing")))
            })
            .collect())
    }

    pub fn has_table(&self, name: &str) -> Stored<bool> {
        let found: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |row| row.get(0),
        )?;
        Ok(found > 0)
    }
}

/// SQLITE_CORRUPT and SQLITE_NOTADB get the original's recovery message
/// (`Sqlite.ts` `damagedDatabaseError`).
fn damaged_or(path: &Path, error: rusqlite::Error) -> StoreError {
    let damaged = matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
    );
    if !damaged {
        return StoreError(error.to_string());
    }
    StoreError(format!(
        "The T3 Code database at {} is damaged or is not a SQLite database, so T3 Code cannot \
         start. To recover, quit T3 Code, then move that file and any -wal and -shm files next to \
         it out of the folder, or replace them with a backup. T3 Code creates a new database on \
         the next start.",
        path.display()
    ))
}
