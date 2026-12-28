//! SQLite storage. All methods are synchronous and short.

mod jobs;
mod kv;
mod lease;
mod people;
mod places;
mod reels;
mod schema;
#[cfg(test)]
mod tests;
pub(crate) mod text;

use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::Context;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};

pub use jobs::{Closed, Job, Taken};
pub use people::{Joined, list_key};
pub use places::{MapPlace, PendingPlace};
pub(crate) use reels::load_reels;
pub use reels::{Deleted, InsertOutcome, Stats};

pub(crate) const MAX_LIMIT: u32 = 200;

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Longest name of a place, tag or keyword.
const MAX_TERM: usize = 200;

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
    owner: Arc<lease::Owner>,
    /// The one sender whose reels this handle can see; `None` sees everyone's.
    library: Option<Arc<str>>,
    /// Whose reel was processed last.
    served: Arc<Mutex<String>>,
}

impl Db {
    /// Creates parent directories and the schema; restricts the file to its owner.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        prepare_files(path)
            .with_context(|| format!("cannot prepare database at {}", path.display()))?;
        // No URI flag: a path is always a path.
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)
            .with_context(|| format!("cannot open database at {}", path.display()))?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        anyhow::ensure!(
            mode.eq_ignore_ascii_case("wal"),
            "cannot enable WAL, got {mode}"
        );
        Self::init(conn, Some(path))
    }

    #[cfg(test)]
    pub fn open_in_memory() -> anyhow::Result<Self> {
        Self::init(Connection::open_in_memory()?, None)
    }

    fn init(mut conn: Connection, path: Option<&Path>) -> anyhow::Result<Self> {
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // FULL: a reel is acknowledged to Instagram once, so it must survive power loss.
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA secure_delete = ON;
             PRAGMA synchronous = FULL;
             PRAGMA temp_store = MEMORY;",
        )?;
        schema::migrate(&mut conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            owner: Arc::new(lease::Owner::new(path)),
            served: Arc::default(),
            library: None,
        })
    }

    /// The same database, limited to one sender's reels: what they can list,
    /// search, open, change and delete. Anything a person asks for goes through
    /// this; only the operator and the worker use the unlimited handle.
    #[must_use]
    pub fn library(&self, sender_id: &str) -> Self {
        Self {
            library: Some(sender_id.into()),
            ..self.clone()
        }
    }

    pub(crate) fn only(&self) -> Option<&str> {
        self.library.as_deref()
    }

    /// The connection, usable even after a panic elsewhere poisoned the mutex.
    pub(crate) fn lock(&self) -> MutexGuard<'_, Connection> {
        let conn = self.conn.lock().unwrap_or_else(PoisonError::into_inner);
        if !conn.is_autocommit() {
            // Nothing holds a transaction across calls, so this one was abandoned.
            if let Err(e) = conn.execute_batch("ROLLBACK") {
                tracing::error!(error = %e, "cannot roll back abandoned transaction");
            }
        }
        conn
    }

    /// Runs `f` in one write transaction. Taking the write lock up front avoids
    /// upgrade deadlocks with other processes using the same file.
    fn write<T>(&self, f: impl FnOnce(&Transaction<'_>) -> anyhow::Result<T>) -> anyhow::Result<T> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    pub fn owner_alive(&self, owner: &str) -> bool {
        self.owner.is_alive(owner)
    }

    pub fn owner_id(&self) -> &str {
        &self.owner.id
    }

    /// Fails if the database cannot be read.
    pub fn ping(&self) -> anyhow::Result<()> {
        self.lock()
            .query_row("SELECT 1 FROM reels LIMIT 1", [], |_| Ok(()))
            .optional()?;
        Ok(())
    }

    /// Deleted content must not linger in the write-ahead log. Best effort: the
    /// delete is already committed, and the next checkpoint will catch up.
    fn flush_deleted(&self, removed: usize) {
        if removed == 0 {
            return;
        }
        if let Err(e) = self.lock().execute_batch("PRAGMA wal_checkpoint(TRUNCATE)") {
            tracing::warn!(error = %e, "checkpoint after delete failed");
        }
    }
}

/// Creates the directory and an owner-only database file before SQLite sees them;
/// SQLite gives its `-wal` and `-shm` files the same mode as the database.
fn prepare_files(path: &Path) -> std::io::Result<()> {
    // A bare file name must not change the permissions of the working directory.
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && *p != Path::new("."));
    // Narrowing a directory to 0600 would lock its owner out of it.
    if path.is_dir() {
        return Err(std::io::Error::from(std::io::ErrorKind::IsADirectory));
    }

    #[cfg(unix)]
    {
        use std::{
            fs::{DirBuilder, OpenOptions, Permissions, set_permissions},
            io::ErrorKind,
            os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        };

        if let Some(dir) = parent {
            DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
            set_permissions(dir, Permissions::from_mode(0o700))?;
        }
        // Only ever open the file when creating it: closing a second descriptor on a
        // database already in use would drop SQLite's locks.
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
        {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        set_permissions(path, Permissions::from_mode(0o600))?;
        for suffix in ["-wal", "-shm"] {
            let mut side = path.as_os_str().to_owned();
            side.push(suffix);
            match set_permissions(&side, Permissions::from_mode(0o600)) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    #[cfg(not(unix))]
    if let Some(dir) = parent {
        std::fs::create_dir_all(dir)?;
    }
    Ok(())
}

pub(crate) fn query_ids(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> anyhow::Result<Vec<i64>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params, |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}
