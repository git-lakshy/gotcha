//! Tells which process holds a job lease, so that the leases of a process that
//! has gone can be taken over at once while those of a live one are left alone.
//!
//! Each process that claims a job keeps a locked file beside the database. The
//! kernel drops the lock when the process ends, however it ends.

use std::{
    ffi::OsString,
    fs::{File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Debug)]
pub(super) struct Owner {
    pub id: String,
    /// The database file; `None` in memory, where no other process can exist.
    database: Option<PathBuf>,
    lock: Mutex<Option<File>>,
}

impl Owner {
    pub fn new(database: Option<&Path>) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let id = format!(
            "{:x}-{nanos:x}-{:x}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        Self {
            id,
            database: database.map(Path::to_path_buf),
            lock: Mutex::new(None),
        }
    }

    fn path_of(&self, id: &str) -> Option<PathBuf> {
        let mut name = OsString::from(self.database.as_ref()?);
        name.push(".lease-");
        name.push(id);
        Some(name.into())
    }

    /// Takes this process's lock. Call before writing its id into a lease.
    pub fn hold(&self) -> io::Result<()> {
        let mut lock = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        if lock.is_some() {
            return Ok(());
        }
        let Some(path) = self.path_of(&self.id) else {
            return Ok(());
        };
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        loop {
            let file = options.open(&path)?;
            // Only another process checking on this one can hold it, briefly.
            file.lock()?;
            // And that check may have removed the file before it was locked.
            if path.exists() {
                *lock = Some(file);
                return Ok(());
            }
        }
    }

    /// Removes the lock files of processes that ended without tidying up.
    pub fn sweep(&self) {
        let Some(database) = &self.database else {
            return;
        };
        let Some(name) = database.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        let parent = database.parent().filter(|p| !p.as_os_str().is_empty());
        let Ok(entries) = std::fs::read_dir(parent.unwrap_or_else(|| Path::new("."))) else {
            return;
        };
        let prefix = format!("{name}.lease-");
        for entry in entries.flatten() {
            let name = entry.file_name();
            if let Some(id) = name.to_str().and_then(|n| n.strip_prefix(&prefix)) {
                // Removes the file if nobody holds it.
                self.is_alive(id);
            }
        }
    }

    /// Whether the process behind `id` may still be running. When unsure, yes.
    pub fn is_alive(&self, id: &str) -> bool {
        if id == self.id {
            return true;
        }
        // Ids are hex and dashes; anything else must not reach the file system.
        if !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return false;
        }
        let Some(path) = self.path_of(id) else {
            return false;
        };
        match File::open(&path) {
            Ok(file) => match file.try_lock() {
                Ok(()) => {
                    let _ = std::fs::remove_file(&path);
                    false
                }
                Err(TryLockError::WouldBlock | TryLockError::Error(_)) => true,
            },
            Err(e) => e.kind() != io::ErrorKind::NotFound,
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let held = self.lock.get_mut().unwrap_or_else(PoisonError::into_inner);
        if held.is_some()
            && let Some(path) = self.path_of(&self.id)
        {
            let _ = std::fs::remove_file(path);
        }
    }
}
