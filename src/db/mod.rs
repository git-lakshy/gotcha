//! SQLite storage and job queue. All methods are synchronous and short.

mod lease;
mod schema;
#[cfg(test)]
mod tests;
pub(crate) mod text;

use std::{
    collections::HashSet,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::Context;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior, params,
};

use crate::types::{
    Category, ExtractedPlace, Extraction, NewReel, Place, Reel, ReelStatus, now, truncate,
};

pub(crate) const MAX_LIMIT: u32 = 200;

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

// Generous bounds that only stop a runaway model or client from bloating the database.
const MAX_TEXT: usize = 16 * 1024;
const MAX_TRANSCRIPT: usize = 200 * 1024;
const MAX_TERM: usize = 200;
const MAX_TAGS: usize = 64;
const MAX_KEYWORDS: usize = 128;
const MAX_PLACES: usize = 50;
const PUT_OFF: &str = "put off";
const MAX_ERROR: usize = 2000;
const MAX_NOTE: usize = 4000;
/// Stored webhooks are a debugging aid: whichever limit is hit, the oldest go.
pub const MAX_RAW_ROWS: usize = 2000;
pub const MAX_RAW_BYTES: usize = 16 * 1024 * 1024;

/// Anyone can join, so the list has a ceiling.
const WAITLIST_MAX: i64 = 10_000;

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
    owner: Arc<lease::Owner>,
    /// The one sender whose reels this handle can see; `None` sees everyone's.
    library: Option<Arc<str>>,
    /// Whose reel was processed last.
    served: Arc<Mutex<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertOutcome {
    /// Stored and a processing job queued, atomically.
    Inserted(i64),
    /// Same message attachment, reel_video_id or source_url is already stored.
    Duplicate(i64),
    /// Already stored, and the new words (or a missing caption) were added to it.
    /// Unless the reel had failed, it has been queued again.
    Updated(i64),
    /// Already stored, and its note has no room for the new words.
    NoteFull(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Joined {
    Now,
    Before,
    /// There is no room for another person.
    Full,
}

impl InsertOutcome {
    pub fn id(self) -> i64 {
        match self {
            Self::Inserted(id) | Self::Duplicate(id) | Self::Updated(id) | Self::NoteFull(id) => id,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Job {
    pub id: i64,
    pub reel_id: i64,
    /// Counts this claim, so the first run sees 1.
    pub attempts: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Deleted {
    pub count: usize,
    /// Recorded files of the deleted reels, relative to the data directory.
    pub files: Vec<String>,
    /// The deleted reels, whose unrecorded files must go too.
    pub ids: Vec<i64>,
    /// Reels that stayed but lost unsent words, and were queued again.
    pub rewritten: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Closed {
    /// False if the reel was deleted or queued again meanwhile.
    pub existed: bool,
    /// The sender has not been told yet; the caller now has to.
    pub notify: bool,
}

#[derive(Debug, Clone, Copy)]
pub enum Taken {
    Job(Job),
    /// Another live process is working on it.
    Busy,
    Missing,
}

#[derive(Debug, Clone)]
pub struct PendingPlace {
    pub place_id: i64,
    pub name: String,
    pub city: Option<String>,
    pub country: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MapPlace {
    pub place_id: i64,
    pub reel_id: i64,
    pub name: String,
    pub city: Option<String>,
    pub category: Category,
    pub summary: String,
    pub source_url: Option<String>,
    pub lat: f64,
    pub lon: f64,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Stats {
    pub total: u64,
    pub pending: u64,
    pub failed: u64,
    pub by_category: Vec<(Category, u64)>,
    pub places: u64,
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

    /// Stores a reel, or recognises it and records that this message refers to
    /// it too, adding any new words.
    pub fn insert_reel(&self, reel: &NewReel) -> anyhow::Result<InsertOutcome> {
        self.write(|tx| insert(tx, reel))
    }

    /// Like `insert_reel`, but a new reel's job starts out leased to this process,
    /// so that nobody else takes it before its file is in place.
    pub fn insert_reel_held(
        &self,
        reel: &NewReel,
        now: i64,
        lease_secs: i64,
    ) -> anyhow::Result<(InsertOutcome, Option<Job>)> {
        self.owner.hold().context("cannot take the lease lock")?;
        self.write(|tx| {
            let outcome = insert(tx, reel)?;
            let job = match outcome {
                InsertOutcome::Inserted(id) => Some(self.lease_reel(tx, id, now, lease_secs)?),
                _ => None,
            };
            Ok((outcome, job))
        })
    }

    /// Queues one reel again and leases the job to this process, unless a live
    /// process is already working on it.
    pub fn take_reel(&self, reel_id: i64, now: i64, lease_secs: i64) -> anyhow::Result<Taken> {
        self.owner.hold().context("cannot take the lease lock")?;
        self.write(|tx| {
            let owner: Option<Option<String>> = tx
                .query_row(
                    "SELECT lease_owner FROM jobs WHERE reel_id = ?1 AND lease_until > ?2",
                    params![reel_id, now],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(Some(owner)) = owner
                && owner != self.owner.id
                && self.owner.is_alive(&owner)
            {
                return Ok(Taken::Busy);
            }
            if !queue(tx, reel_id)? {
                return Ok(Taken::Missing);
            }
            Ok(Taken::Job(self.lease_reel(tx, reel_id, now, lease_secs)?))
        })
    }

    fn lease_reel(
        &self,
        tx: &Transaction<'_>,
        reel_id: i64,
        now: i64,
        lease_secs: i64,
    ) -> anyhow::Result<Job> {
        let id = tx.query_row(
            "UPDATE jobs SET attempts = 1, lease_until = ?2, lease_owner = ?3
              WHERE reel_id = ?1 RETURNING id",
            params![reel_id, now.saturating_add(lease_secs), self.owner.id],
            |r| r.get(0),
        )?;
        Ok(Job {
            id,
            reel_id,
            attempts: 1,
        })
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

    pub fn get_reel(&self, id: i64) -> anyhow::Result<Option<Reel>> {
        let reel = load_reel(&self.lock(), id)?;
        Ok(reel.filter(|r| self.only().is_none_or(|s| r.sender_id == s)))
    }

    /// Newest first.
    pub fn recent(&self, limit: u32, offset: u32) -> anyhow::Result<Vec<Reel>> {
        let conn = self.lock();
        let ids = query_ids(
            &conn,
            "SELECT id FROM reels WHERE ?3 IS NULL OR sender_id = ?3
              ORDER BY created_at DESC, id DESC LIMIT ?1 OFFSET ?2",
            params![limit.min(MAX_LIMIT), offset, self.only()],
        )?;
        load_reels(&conn, &ids)
    }

    pub fn by_category(&self, category: Category, limit: u32) -> anyhow::Result<Vec<Reel>> {
        self.category_page(category, limit, 0)
    }

    /// Newest first, skipping the first `offset`.
    pub fn category_page(
        &self,
        category: Category,
        limit: u32,
        offset: u32,
    ) -> anyhow::Result<Vec<Reel>> {
        let conn = self.lock();
        let ids = query_ids(
            &conn,
            "SELECT id FROM reels WHERE category = ?1 AND (?4 IS NULL OR sender_id = ?4)
              ORDER BY created_at DESC, id DESC LIMIT ?2 OFFSET ?3",
            params![category.as_str(), limit.min(MAX_LIMIT), offset, self.only()],
        )?;
        load_reels(&conn, &ids)
    }

    pub fn by_place(&self, query: &str, limit: u32) -> anyhow::Result<Vec<Reel>> {
        let needle = text::fold(truncate(query, MAX_TERM));
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let like = |needle: &str| {
            let escaped = needle
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            format!("%{escaped}%")
        };
        let pattern = like(&needle);
        let other = crate::search::other_name(&needle).map_or_else(|| pattern.clone(), like);
        let conn = self.lock();
        let ids = query_ids(
            &conn,
            "SELECT r.id FROM reels r WHERE (?4 IS NULL OR r.sender_id = ?4) AND EXISTS (
                 SELECT 1 FROM places p WHERE p.reel_id = r.id AND (
                     p.name_fold LIKE ?1 ESCAPE '\\'
                     OR p.city_fold LIKE ?1 ESCAPE '\\'
                     OR p.city_fold LIKE ?3 ESCAPE '\\'
                     OR p.country_fold LIKE ?1 ESCAPE '\\'))
             ORDER BY r.created_at DESC, r.id DESC LIMIT ?2",
            params![pattern, limit.min(MAX_LIMIT), other, self.only()],
        )?;
        load_reels(&conn, &ids)
    }

    pub fn delete_reel(&self, id: i64) -> anyhow::Result<Deleted> {
        let (deleted, purged) = self.write(|tx| {
            let ids = query_ids(
                tx,
                "SELECT id FROM reels WHERE id = ?1 AND (?2 IS NULL OR sender_id = ?2)",
                params![id, self.only()],
            )?;
            delete_reels(tx, &ids)
        })?;
        self.flush_deleted(deleted.count + purged);
        Ok(deleted)
    }

    /// Takes back one message: its stored webhooks go, so do the words it added,
    /// and a reel that no other message refers to is deleted.
    pub fn delete_by_message(&self, sender_id: &str, message_id: &str) -> anyhow::Result<Deleted> {
        let (deleted, purged) = self.write(|tx| {
            let purged = purge_message(tx, message_id)?;
            let ids = query_ids(
                tx,
                "SELECT reel_id FROM reel_messages WHERE sender_id = ?1 AND message_id = ?2
                 UNION
                 SELECT id FROM reels WHERE sender_id = ?1 AND message_id = ?2
                 ORDER BY 1",
                params![sender_id, message_id],
            )?;
            let mut doomed = Vec::new();
            let mut rewritten = 0;
            for id in ids {
                tx.execute(
                    "DELETE FROM reel_messages
                      WHERE reel_id = ?1 AND sender_id = ?2 AND message_id = ?3",
                    params![id, sender_id, message_id],
                )?;
                let others: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM reel_messages WHERE reel_id = ?1)",
                    [id],
                    |r| r.get(0),
                )?;
                if !others {
                    doomed.push(id);
                } else if drop_unsent_words(tx, id)? {
                    rewritten += 1;
                }
            }
            let (mut deleted, more) = delete_reels(tx, &doomed)?;
            deleted.rewritten = rewritten;
            if rewritten > 0 {
                prune_geocode_cache(tx)?;
            }
            Ok((deleted, purged + more))
        })?;
        self.flush_deleted(deleted.count + deleted.rewritten + purged);
        Ok(deleted)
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

    /// Stores file paths. Returns false if the reel no longer exists.
    pub fn set_media(
        &self,
        id: i64,
        video_path: Option<&str>,
        thumbnail_path: Option<&str>,
    ) -> anyhow::Result<bool> {
        let changed = self.lock().execute(
            "UPDATE reels SET video_path = ?2, thumbnail_path = ?3 WHERE id = ?1",
            params![id, video_path, thumbnail_path],
        )?;
        Ok(changed > 0)
    }

    /// The caption found behind a link. One that came with the reel stays.
    pub fn set_caption(&self, id: i64, caption: &str) -> anyhow::Result<()> {
        self.lock().execute(
            "UPDATE reels SET caption = ?2 WHERE id = ?1 AND trim(caption) = ''",
            params![id, truncate(caption.trim(), MAX_TEXT)],
        )?;
        Ok(())
    }

    /// Counts one more reel from this person on this day. False if that is over
    /// the limit. Kept apart from the reels, so deleting them does not reset it.
    pub fn charge(&self, sender_id: &str, day: i64, limit: u32) -> anyhow::Result<bool> {
        let key = quota_key(sender_id);
        self.write(|tx| {
            let stored: Option<String> = tx
                .query_row("SELECT value FROM kv WHERE key = ?1", [&key], |r| r.get(0))
                .optional()?;
            let used = stored
                .as_deref()
                .and_then(|v| v.split_once(':'))
                .filter(|(d, _)| *d == day.to_string())
                .and_then(|(_, n)| n.parse::<u32>().ok())
                .unwrap_or(0);
            if used >= limit {
                return Ok(false);
            }
            put_pairs(tx, &[(&key, &format!("{day}:{}", used + 1))])?;
            Ok(true)
        })
    }

    /// Lets a person in who has not written before, unless `most` people are in.
    pub fn join(&self, sender_id: &str, now: i64, most: u32) -> anyhow::Result<Joined> {
        self.write(|tx| {
            let known: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM people WHERE sender_id = ?1)",
                [sender_id],
                |r| r.get(0),
            )?;
            if known {
                return Ok(Joined::Before);
            }
            let people: u32 = tx.query_row("SELECT count(*) FROM people", [], |r| r.get(0))?;
            if people >= most {
                return Ok(Joined::Full);
            }
            tx.execute(
                "INSERT INTO people (sender_id, joined_at) VALUES (?1, ?2)",
                params![sender_id, now],
            )?;
            Ok(Joined::Now)
        })
    }

    /// Everyone who joined: sender id, when, and how many reels they keep.
    pub fn people(&self) -> anyhow::Result<Vec<(String, i64, u32)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT p.sender_id, p.joined_at, count(r.id) FROM people p
               LEFT JOIN reels r ON r.sender_id = p.sender_id
              GROUP BY p.sender_id ORDER BY p.joined_at",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Everything kept about one person: reels, stored messages and their count
    /// for the day. The caller removes the files.
    pub fn forget(&self, sender_id: &str) -> anyhow::Result<Deleted> {
        let (deleted, purged) = self.write(|tx| {
            let ids = query_ids(tx, "SELECT id FROM reels WHERE sender_id = ?1", [sender_id])?;
            let (deleted, purged) = delete_reels(tx, &ids)?;
            for key in [quota_key(sender_id), list_key(sender_id)] {
                tx.execute("DELETE FROM kv WHERE key = ?1", [key])?;
            }
            tx.execute("DELETE FROM people WHERE sender_id = ?1", [sender_id])?;
            // Their searches and commands too, which belong to no reel.
            Ok((deleted, purged + purge_message(tx, sender_id)?))
        })?;
        self.flush_deleted(deleted.count + purged);
        Ok(deleted)
    }

    /// Replaces transcript, summary, tags, keywords and places and marks the reel ready.
    /// Keeps a locked category. Returns false if the reel no longer exists.
    pub fn save_extraction(
        &self,
        id: i64,
        transcript: &str,
        extraction: &Extraction,
    ) -> anyhow::Result<bool> {
        let tags = serde_json::to_string(&clean_terms(&extraction.tags, MAX_TAGS))?;
        let keywords = serde_json::to_string(&clean_terms(&extraction.keywords, MAX_KEYWORDS))?;
        self.write(|tx| {
            let changed = tx.execute(
                "UPDATE reels SET transcript = ?2, summary = ?3, tags = ?4, keywords = ?5,
                        title = ?7,
                        category = CASE WHEN category_locked THEN category ELSE ?6 END,
                        status = 'ready'
                  WHERE id = ?1",
                params![
                    id,
                    truncate(transcript, MAX_TRANSCRIPT),
                    truncate(&extraction.summary, MAX_TEXT),
                    tags,
                    keywords,
                    extraction.category.as_str(),
                    truncate(&extraction.title, MAX_TERM),
                ],
            )?;
            if changed == 0 {
                return Ok(false);
            }
            replace_places(tx, id, &extraction.places)?;
            reindex(tx, id)?;
            Ok(true)
        })
    }

    /// Sets and locks the category. Returns false if the reel does not exist.
    pub fn set_category(&self, id: i64, category: Category) -> anyhow::Result<bool> {
        let changed = self.lock().execute(
            "UPDATE reels SET category = ?2, category_locked = 1
              WHERE id = ?1 AND (?3 IS NULL OR sender_id = ?3)",
            params![id, category.as_str(), self.only()],
        )?;
        Ok(changed > 0)
    }

    pub fn stats(&self) -> anyhow::Result<Stats> {
        let conn = self.lock();
        let count = |sql: &str| -> anyhow::Result<u64> {
            let n: i64 = conn.query_row(sql, [self.only()], |r| r.get(0))?;
            Ok(u64::try_from(n)?)
        };
        let mut by_category = Vec::new();
        for category in Category::ALL {
            let n: i64 = conn.query_row(
                "SELECT count(*) FROM reels
                  WHERE category = ?1 AND (?2 IS NULL OR sender_id = ?2)",
                params![category.as_str(), self.only()],
                |r| r.get(0),
            )?;
            if n > 0 {
                by_category.push((category, u64::try_from(n)?));
            }
        }
        // Stable sort: ties stay in `Category::ALL` order.
        by_category.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        Ok(Stats {
            total: count("SELECT count(*) FROM reels WHERE ?1 IS NULL OR sender_id = ?1")?,
            pending: count(
                "SELECT count(*) FROM reels
                  WHERE status = 'pending' AND (?1 IS NULL OR sender_id = ?1)",
            )?,
            failed: count(
                "SELECT count(*) FROM reels
                  WHERE status = 'failed' AND (?1 IS NULL OR sender_id = ?1)",
            )?,
            by_category,
            places: count(
                "SELECT count(*) FROM places p JOIN reels r ON r.id = p.reel_id
                  WHERE ?1 IS NULL OR r.sender_id = ?1",
            )?,
        })
    }

    /// Takes a due job and leases it. People take turns, each with their oldest
    /// reel, so that one who shares fifty does not hold up another who shares
    /// one. An expired lease, or one held by a process that has gone, makes a job
    /// due again.
    pub fn claim_job(&self, now: i64, lease_secs: i64) -> anyhow::Result<Option<Job>> {
        self.claim_job_except(now, lease_secs, &HashSet::new())
    }

    /// As `claim_job`, passing over these reels.
    pub fn claim_job_except(
        &self,
        now: i64,
        lease_secs: i64,
        busy: &HashSet<i64>,
    ) -> anyhow::Result<Option<Job>> {
        let busy = serde_json::to_string(busy)?;
        self.owner.hold().context("cannot take the lease lock")?;
        let mut served = self.served.lock().unwrap_or_else(PoisonError::into_inner);
        // One write transaction, so two claimers can never get the same job.
        self.write(|tx| {
            self.reap(tx)?;
            let job = tx
                .query_row(
                    "UPDATE jobs SET attempts = attempts + 1, lease_until = ?2, lease_owner = ?3
                      WHERE id = (SELECT j.id FROM jobs j JOIN reels r ON r.id = j.reel_id
                                   WHERE j.run_at <= ?1
                                     AND (j.lease_until IS NULL OR j.lease_until <= ?1)
                                     AND j.reel_id NOT IN (SELECT value FROM json_each(?5))
                                   ORDER BY r.sender_id <= ?4, r.sender_id, j.id LIMIT 1)
                     RETURNING id, reel_id, attempts",
                    params![
                        now,
                        now.saturating_add(lease_secs),
                        self.owner.id,
                        *served,
                        busy
                    ],
                    |r| {
                        Ok(Job {
                            id: r.get(0)?,
                            reel_id: r.get(1)?,
                            attempts: u32::try_from(r.get::<_, i64>(2)?).unwrap_or(u32::MAX),
                        })
                    },
                )
                .optional()?;
            if let Some(job) = &job {
                *served = tx.query_row(
                    "SELECT sender_id FROM reels WHERE id = ?1",
                    [job.reel_id],
                    |r| r.get(0),
                )?;
            }
            Ok(job)
        })
    }

    fn reap(&self, tx: &Transaction<'_>) -> anyhow::Result<()> {
        let owners: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT DISTINCT lease_owner FROM jobs
                  WHERE lease_until IS NOT NULL AND lease_owner IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        for owner in owners.iter().filter(|o| !self.owner.is_alive(o)) {
            tx.execute(
                "UPDATE jobs SET lease_until = NULL, lease_owner = NULL WHERE lease_owner = ?1",
                [owner],
            )?;
        }
        Ok(())
    }

    pub fn job_exists(&self, job_id: i64) -> anyhow::Result<bool> {
        Ok(self.lock().query_row(
            "SELECT EXISTS (SELECT 1 FROM jobs WHERE id = ?1)",
            [job_id],
            |r| r.get(0),
        )?)
    }

    /// Removes a finished job and takes over the duty to tell the sender, in one
    /// step, so that a crash cannot lose it in between.
    pub fn complete_job(&self, job_id: i64) -> anyhow::Result<Closed> {
        self.write(|tx| close_job(tx, job_id))
    }

    /// With `retry_at`, the job runs again then; without, the job is dropped and the reel marked failed.
    pub fn fail_job(
        &self,
        job_id: i64,
        error: &str,
        retry_at: Option<i64>,
    ) -> anyhow::Result<Closed> {
        self.write(|tx| {
            if let Some(at) = retry_at {
                let changed = tx.execute(
                    "UPDATE jobs SET run_at = ?2, lease_until = NULL, lease_owner = NULL,
                            last_error = ?3
                      WHERE id = ?1",
                    params![job_id, at, truncate(error, MAX_ERROR)],
                )?;
                Ok(Closed {
                    existed: changed > 0,
                    notify: false,
                })
            } else {
                tx.execute(
                    "UPDATE reels SET status = 'failed',
                            category = CASE WHEN category_locked THEN category ELSE 'missed' END
                      WHERE id = (SELECT reel_id FROM jobs WHERE id = ?1)",
                    [job_id],
                )?;
                close_job(tx, job_id)
            }
        })
    }

    /// Leaves a job until `run_at` without counting this go. True if its sender is
    /// waiting to hear about it and has not been told of the delay yet.
    pub fn put_off_job(&self, job_id: i64, run_at: i64) -> anyhow::Result<bool> {
        self.write(|tx| {
            let tell = tx
                .query_row(
                    "SELECT r.needs_notify AND j.last_error IS NOT ?2
                       FROM jobs j JOIN reels r ON r.id = j.reel_id WHERE j.id = ?1",
                    params![job_id, PUT_OFF],
                    |r| r.get(0),
                )
                .optional()?;
            tx.execute(
                "UPDATE jobs SET attempts = MAX(attempts - 1, 0), run_at = ?2, last_error = ?3,
                        lease_until = NULL, lease_owner = NULL
                  WHERE id = ?1",
                params![job_id, run_at, PUT_OFF],
            )?;
            Ok(tell.unwrap_or(false))
        })
    }

    /// Releases the leases no live process holds. Call once at startup.
    pub fn release_jobs(&self) -> anyhow::Result<()> {
        self.owner.sweep();
        self.write(|tx| {
            self.reap(tx)?;
            tx.execute(
                "UPDATE jobs SET lease_until = NULL, lease_owner = NULL
                  WHERE lease_owner IS NULL OR lease_owner = ?1",
                [&self.owner.id],
            )?;
            Ok(())
        })
    }

    /// Queues a stored reel for processing again. Returns false if it does not exist.
    pub fn requeue(&self, reel_id: i64) -> anyhow::Result<bool> {
        self.write(|tx| queue(tx, reel_id))
    }

    /// Queues a failed reel again, for one that is shared a second time: with the
    /// fresh media URL if the first one expired. `drop_media` forgets the stored
    /// files, which the caller then removes. The sender is told the outcome.
    /// Returns false unless the reel exists and has failed.
    pub fn revive_failed(
        &self,
        reel_id: i64,
        source_url: Option<&str>,
        drop_media: bool,
    ) -> anyhow::Result<bool> {
        self.write(|tx| {
            // A URL that names another reel stays there: it must remain unique.
            let changed = tx.execute(
                "UPDATE reels SET status = 'pending', needs_notify = 1, summary = '', title = '',
                        source_url = CASE
                            WHEN ?2 IS NULL OR EXISTS (
                                SELECT 1 FROM reels o WHERE o.source_url = ?2 AND o.id != ?1
                                   AND o.sender_id = reels.sender_id)
                            THEN source_url ELSE ?2 END,
                        video_path = CASE WHEN ?3 THEN NULL ELSE video_path END,
                        thumbnail_path = CASE WHEN ?3 THEN NULL ELSE thumbnail_path END
                  WHERE id = ?1 AND status = 'failed'",
                params![reel_id, source_url, drop_media],
            )?;
            if changed == 0 {
                return Ok(false);
            }
            replace_job(tx, reel_id)?;
            reindex(tx, reel_id)?;
            Ok(true)
        })
    }

    /// Places never geocoded, oldest first.
    pub fn places_to_geocode(&self, limit: u32) -> anyhow::Result<Vec<PendingPlace>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, name, city, country FROM places WHERE geocoded = 0 ORDER BY id LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit.min(MAX_LIMIT)], |r| {
            Ok(PendingPlace {
                place_id: r.get(0)?,
                name: r.get(1)?,
                city: r.get(2)?,
                country: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Records the result; `None` means looked up and not found, so it is not retried.
    pub fn set_place_location(
        &self,
        place_id: i64,
        location: Option<(f64, f64)>,
    ) -> anyhow::Result<()> {
        let (lat, lon) = coordinates(location);
        self.lock().execute(
            "UPDATE places SET lat = ?2, lon = ?3, geocoded = 1 WHERE id = ?1",
            params![place_id, lat, lon],
        )?;
        Ok(())
    }

    pub fn map_places(&self, category: Option<Category>) -> anyhow::Result<Vec<MapPlace>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT p.id, p.reel_id, p.name, p.city, r.category, r.summary, r.source_url,
                    p.lat, p.lon
               FROM places p JOIN reels r ON r.id = p.reel_id
              WHERE p.lat IS NOT NULL AND p.lon IS NOT NULL
                AND (?1 IS NULL OR r.category = ?1)
                AND (?2 IS NULL OR r.sender_id = ?2)
              ORDER BY r.created_at DESC, r.id DESC, p.position, p.id",
        )?;
        let rows = stmt.query_map(params![category.map(Category::as_str), self.only()], |r| {
            Ok(MapPlace {
                place_id: r.get(0)?,
                reel_id: r.get(1)?,
                name: r.get(2)?,
                city: r.get(3)?,
                category: category_column(r, 4)?,
                summary: r.get(5)?,
                source_url: r.get(6)?,
                lat: r.get(7)?,
                lon: r.get(8)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Outer `None`: never looked up. Inner `None`: looked up, not found.
    pub fn geocode_cache_get(&self, query: &str) -> anyhow::Result<Option<Option<(f64, f64)>>> {
        let found = self
            .lock()
            .query_row(
                "SELECT lat, lon FROM geocode_cache WHERE query = ?1",
                [query],
                |r| {
                    let lat: Option<f64> = r.get(0)?;
                    let lon: Option<f64> = r.get(1)?;
                    Ok(lat.zip(lon))
                },
            )
            .optional()?;
        Ok(found)
    }

    #[cfg(test)]
    pub fn geocode_cache_put(
        &self,
        query: &str,
        location: Option<(f64, f64)>,
    ) -> anyhow::Result<()> {
        let (lat, lon) = coordinates(location);
        self.lock().execute(
            "INSERT INTO geocode_cache (query, lat, lon) VALUES (?1, ?2, ?3)
             ON CONFLICT (query) DO UPDATE SET lat = excluded.lat, lon = excluded.lon",
            params![query, lat, lon],
        )?;
        Ok(())
    }

    /// Writes all the pairs in one step, so none is seen without the others.
    pub fn kv_set_many(&self, pairs: &[(&str, &str)]) -> anyhow::Result<()> {
        self.write(|tx| put_pairs(tx, pairs))
    }

    /// Like `kv_set_many`, but only while `key` still holds `value`. Returns
    /// whether it did.
    pub fn kv_set_guarded(
        &self,
        key: &str,
        value: &str,
        pairs: &[(&str, &str)],
    ) -> anyhow::Result<bool> {
        self.write(|tx| {
            let current: Option<String> = tx
                .query_row("SELECT value FROM kv WHERE key = ?1", [key], |r| r.get(0))
                .optional()?;
            if current.as_deref() != Some(value) {
                return Ok(false);
            }
            put_pairs(tx, pairs)?;
            Ok(true)
        })
    }

    pub fn geocode_cache_put_for(
        &self,
        place_id: i64,
        query: &str,
        location: Option<(f64, f64)>,
    ) -> anyhow::Result<()> {
        let (lat, lon) = coordinates(location);
        // Nothing is cached for a place deleted while it was being looked up.
        self.lock().execute(
            "INSERT INTO geocode_cache (query, lat, lon)
             SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM places WHERE id = ?4)
             ON CONFLICT (query) DO UPDATE SET lat = excluded.lat, lon = excluded.lon",
            params![query, lat, lon, place_id],
        )?;
        Ok(())
    }

    /// Adds a contact, once. False if the list is full and it is not on it.
    pub fn join_waitlist(&self, contact: &str, now: i64) -> anyhow::Result<bool> {
        self.write(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO waitlist (contact, added_at)
                 SELECT ?1, ?2 WHERE (SELECT COUNT(*) FROM waitlist) < ?3",
                params![contact, now, WAITLIST_MAX],
            )?;
            Ok(tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM waitlist WHERE contact = ?1)",
                [contact],
                |r| r.get(0),
            )?)
        })
    }

    /// Everyone waiting, first come first.
    pub fn waitlist(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.lock();
        let mut statement =
            conn.prepare("SELECT contact FROM waitlist ORDER BY added_at, rowid")?;
        let rows = statement.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn leave_waitlist(&self, contact: &str) -> anyhow::Result<bool> {
        let removed =
            self.write(|tx| Ok(tx.execute("DELETE FROM waitlist WHERE contact = ?1", [contact])?))?;
        self.flush_deleted(removed);
        Ok(removed > 0)
    }

    pub fn kv_get(&self, key: &str) -> anyhow::Result<Option<String>> {
        let value = self
            .lock()
            .query_row("SELECT value FROM kv WHERE key = ?1", [key], |r| r.get(0))
            .optional()?;
        Ok(value)
    }

    pub fn kv_set(&self, key: &str, value: &str) -> anyhow::Result<()> {
        self.lock().execute(
            "INSERT INTO kv (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Keeps a webhook body, dropping the oldest ones beyond the size limits.
    pub fn store_raw_event(&self, body: &[u8], now: i64) -> anyhow::Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO raw_events (received_at, body) VALUES (?1, ?2)",
                params![now, body],
            )?;
            tx.execute(
                "DELETE FROM raw_events WHERE id IN (
                     SELECT id FROM (
                         SELECT id,
                                row_number() OVER newest AS n,
                                sum(length(body)) OVER newest AS bytes
                           FROM raw_events
                         WINDOW newest AS (ORDER BY id DESC))
                     WHERE n > ?1 OR bytes > ?2)",
                params![MAX_RAW_ROWS as i64, MAX_RAW_BYTES as i64],
            )?;
            Ok(())
        })
    }

    pub fn purge_raw_events(&self, cutoff: i64) -> anyhow::Result<()> {
        self.lock()
            .execute("DELETE FROM raw_events WHERE received_at < ?1", [cutoff])?;
        Ok(())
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

/// Loads reels in the order given, skipping ids that no longer exist.
pub(crate) fn load_reels(conn: &Connection, ids: &[i64]) -> anyhow::Result<Vec<Reel>> {
    let mut reels = Vec::with_capacity(ids.len());
    for &id in ids {
        if let Some(reel) = load_reel(conn, id)? {
            reels.push(reel);
        }
    }
    Ok(reels)
}

fn load_reel(conn: &Connection, id: i64) -> anyhow::Result<Option<Reel>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, sender_id, message_id, reel_video_id, source_url, caption, note,
                transcript, summary, category, category_locked, tags, keywords,
                thumbnail_path, video_path, status, created_at, title
           FROM reels WHERE id = ?1",
    )?;
    let reel = stmt
        .query_row([id], |r| {
            Ok(Reel {
                id: r.get(0)?,
                sender_id: r.get(1)?,
                message_id: r.get(2)?,
                reel_video_id: r.get(3)?,
                source_url: r.get(4)?,
                caption: r.get(5)?,
                note: r.get(6)?,
                transcript: r.get(7)?,
                title: r.get(17)?,
                summary: r.get(8)?,
                category: category_column(r, 9)?,
                category_locked: r.get(10)?,
                tags: list_column(r, 11)?,
                keywords: list_column(r, 12)?,
                places: Vec::new(),
                thumbnail_path: r.get(13)?,
                video_path: r.get(14)?,
                status: match r.get::<_, String>(15)?.as_str() {
                    "ready" => ReelStatus::Ready,
                    "failed" => ReelStatus::Failed,
                    _ => ReelStatus::Pending,
                },
                created_at: r.get(16)?,
            })
        })
        .optional()?;
    let Some(mut reel) = reel else {
        return Ok(None);
    };
    let mut stmt = conn.prepare_cached(
        "SELECT id, reel_id, name, city, country, lat, lon
           FROM places WHERE reel_id = ?1 ORDER BY position, id",
    )?;
    let rows = stmt.query_map([id], |r| {
        Ok(Place {
            id: r.get(0)?,
            reel_id: r.get(1)?,
            name: r.get(2)?,
            city: r.get(3)?,
            country: r.get(4)?,
            lat: r.get(5)?,
            lon: r.get(6)?,
        })
    })?;
    reel.places = rows.collect::<Result<_, _>>()?;
    Ok(Some(reel))
}

fn category_column(row: &Row<'_>, index: usize) -> rusqlite::Result<Category> {
    Ok(Category::parse(&row.get::<_, String>(index)?).unwrap_or(Category::Other))
}

fn list_column(row: &Row<'_>, index: usize) -> rusqlite::Result<Vec<String>> {
    let json: String = row.get(index)?;
    serde_json::from_str(&json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn insert(tx: &Transaction<'_>, reel: &NewReel) -> anyhow::Result<InsertOutcome> {
    let video_id = non_empty(reel.reel_video_id.as_deref());
    let url = non_empty(reel.source_url.as_deref());
    // In order of certainty, so the same input always names the same reel.
    let existing: Option<i64> = tx
        .query_row(
            "SELECT id FROM (
                 SELECT id, 1 AS rank FROM reels
                  WHERE sender_id = ?1 AND message_id = ?2 AND attachment_index = ?3
                 UNION ALL
                 SELECT id, 2 FROM reels WHERE sender_id = ?1 AND reel_video_id = ?4
                 UNION ALL
                 SELECT id, 3 FROM reels WHERE sender_id = ?1 AND source_url = ?5
             ) ORDER BY rank, id LIMIT 1",
            params![
                reel.sender_id,
                reel.message_id,
                reel.attachment_index,
                video_id,
                url
            ],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        return merge(tx, id, reel);
    }
    tx.execute(
        "INSERT INTO reels (sender_id, message_id, attachment_index, reel_video_id,
                            source_url, caption, note, created_at, needs_notify)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1)",
        params![
            reel.sender_id,
            reel.message_id,
            reel.attachment_index,
            video_id,
            url,
            truncate(&reel.caption, MAX_TEXT),
            "",
            now(),
        ],
    )?;
    let id = tx.last_insert_rowid();
    record_message(tx, id, reel)?;
    // Always derived the same way, so that later messages compare like for like.
    tx.execute(
        "UPDATE reels SET note = ?2 WHERE id = ?1",
        params![id, joined_note(tx, id)?],
    )?;
    tx.execute("INSERT INTO jobs (reel_id) VALUES (?1)", [id])?;
    reindex(tx, id)?;
    Ok(InsertOutcome::Inserted(id))
}

fn record_message(tx: &Transaction<'_>, reel_id: i64, reel: &NewReel) -> anyhow::Result<()> {
    tx.execute(
        "INSERT INTO reel_messages (reel_id, sender_id, message_id, note)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (reel_id, sender_id, message_id) DO UPDATE SET note = CASE
             WHEN excluded.note = '' OR instr(note, excluded.note) > 0 THEN note
             WHEN note = '' THEN excluded.note
             ELSE note || char(10) || excluded.note END",
        params![
            reel_id,
            reel.sender_id,
            reel.message_id,
            truncate(reel.note.trim(), MAX_NOTE)
        ],
    )?;
    Ok(())
}

/// The distinct words of all the messages that refer to a reel, oldest first.
fn joined_note(conn: &Connection, reel_id: i64) -> anyhow::Result<String> {
    let mut stmt = conn.prepare("SELECT note FROM reel_messages WHERE reel_id = ?1 ORDER BY id")?;
    let notes = stmt.query_map([reel_id], |r| r.get::<_, String>(0))?;
    let mut seen = HashSet::new();
    let mut joined = String::new();
    for note in notes {
        let note = note?;
        let note = note.trim();
        if note.is_empty() || !seen.insert(text::fold(note)) {
            continue;
        }
        if !joined.is_empty() {
            joined.push('\n');
        }
        joined.push_str(note);
    }
    Ok(truncate(&joined, MAX_NOTE).to_string())
}

/// Records another message about a stored reel. The reel only changes if the
/// message says something new.
fn merge(tx: &Transaction<'_>, id: i64, reel: &NewReel) -> anyhow::Result<InsertOutcome> {
    let (note, caption, status): (String, String, String) = tx.query_row(
        "SELECT note, caption, status FROM reels WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    record_message(tx, id, reel)?;
    let joined = joined_note(tx, id)?;
    let new_note = joined != note;
    let new_caption = caption.trim().is_empty() && !reel.caption.trim().is_empty();
    if !new_note && !new_caption {
        let said = text::fold(&reel.note);
        let kept = said.is_empty() || text::fold(&note).contains(&said);
        return Ok(if kept {
            InsertOutcome::Duplicate(id)
        } else {
            InsertOutcome::NoteFull(id)
        });
    }
    let caption = if new_caption {
        truncate(&reel.caption, MAX_TEXT)
    } else {
        &caption
    };
    tx.execute(
        "UPDATE reels SET note = ?2, caption = ?3 WHERE id = ?1",
        params![id, joined, caption],
    )?;
    // A failed reel is left for `revive_failed`, which may bring a fresh URL.
    if status != "failed" {
        queue(tx, id)?;
    }
    reindex(tx, id)?;
    Ok(InsertOutcome::Updated(id))
}

/// After an unsend: recomputes the note, and if words went, discards everything
/// derived from them and queues the reel again.
fn drop_unsent_words(tx: &Transaction<'_>, id: i64) -> anyhow::Result<bool> {
    let note: String = tx.query_row("SELECT note FROM reels WHERE id = ?1", [id], |r| r.get(0))?;
    let joined = joined_note(tx, id)?;
    if joined == note {
        return Ok(false);
    }
    tx.execute(
        "UPDATE reels SET note = ?2, summary = '', title = '', tags = '[]', keywords = '[]' WHERE id = ?1",
        params![id, joined],
    )?;
    tx.execute("DELETE FROM places WHERE reel_id = ?1", [id])?;
    queue(tx, id)?;
    reindex(tx, id)?;
    Ok(true)
}

/// A new job id, so a worker still running the old job cannot complete or fail
/// this one.
fn replace_job(tx: &Transaction<'_>, reel_id: i64) -> anyhow::Result<()> {
    tx.execute("DELETE FROM jobs WHERE reel_id = ?1", [reel_id])?;
    tx.execute("INSERT INTO jobs (reel_id) VALUES (?1)", [reel_id])?;
    Ok(())
}

fn queue(tx: &Transaction<'_>, reel_id: i64) -> anyhow::Result<bool> {
    let changed = tx.execute(
        "UPDATE reels SET status = 'pending' WHERE id = ?1",
        [reel_id],
    )?;
    if changed == 0 {
        return Ok(false);
    }
    replace_job(tx, reel_id)?;
    Ok(true)
}

fn close_job(tx: &Transaction<'_>, job_id: i64) -> anyhow::Result<Closed> {
    let reel_id: Option<i64> = tx
        .query_row(
            "DELETE FROM jobs WHERE id = ?1 RETURNING reel_id",
            [job_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(reel_id) = reel_id else {
        return Ok(Closed::default());
    };
    let notify = tx.execute(
        "UPDATE reels SET needs_notify = 0 WHERE id = ?1 AND needs_notify",
        [reel_id],
    )? > 0;
    Ok(Closed {
        existed: true,
        notify,
    })
}

/// Where the ids of the list a person was sent last are kept.
pub fn list_key(sender_id: &str) -> String {
    format!("list:{sender_id}")
}

fn quota_key(sender_id: &str) -> String {
    format!("quota:{sender_id}")
}

fn put_pairs(tx: &Transaction<'_>, pairs: &[(&str, &str)]) -> anyhow::Result<()> {
    for (key, value) in pairs {
        tx.execute(
            "INSERT INTO kv (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
    }
    Ok(())
}

/// Drops the stored webhooks that quote this message id, or this person's id.
fn purge_message(tx: &Transaction<'_>, message_id: &str) -> anyhow::Result<usize> {
    if message_id.is_empty() {
        return Ok(0);
    }
    // Matched as a quoted JSON string, so one id cannot match inside another.
    let quoted = serde_json::to_string(message_id)?;
    // Some JSON encoders, Meta's among them, write "/" as "\/".
    Ok(tx.execute(
        "DELETE FROM raw_events
          WHERE instr(body, CAST(?1 AS BLOB)) > 0 OR instr(body, CAST(?2 AS BLOB)) > 0",
        params![quoted, quoted.replace('/', "\\/")],
    )?)
}

fn prune_geocode_cache(tx: &Transaction<'_>) -> anyhow::Result<()> {
    let used: HashSet<String> = {
        let mut stmt = tx.prepare("SELECT name, city, country FROM places")?;
        let rows = stmt.query_map([], |r| {
            Ok(text::place_query(
                &r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?.as_deref(),
                r.get::<_, Option<String>>(2)?.as_deref(),
            ))
        })?;
        rows.filter_map(Result::transpose)
            .map(|q| q.map(|q| q.to_lowercase()))
            .collect::<Result<_, _>>()?
    };
    let cached: Vec<String> = {
        let mut stmt = tx.prepare("SELECT query FROM geocode_cache")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    for query in cached.iter().filter(|q| !used.contains(*q)) {
        tx.execute("DELETE FROM geocode_cache WHERE query = ?1", [query])?;
    }
    Ok(())
}

/// Deletes reels (jobs, places, message records and search rows follow), every
/// stored webhook that quotes one of their messages and their cached places.
/// Also returns how many webhooks went.
fn delete_reels(tx: &Transaction<'_>, ids: &[i64]) -> anyhow::Result<(Deleted, usize)> {
    let mut deleted = Deleted::default();
    let mut messages = HashSet::new();
    for &id in ids {
        {
            let mut stmt = tx.prepare("SELECT message_id FROM reel_messages WHERE reel_id = ?1")?;
            for message_id in stmt.query_map([id], |r| r.get::<_, String>(0))? {
                messages.insert(message_id?);
            }
        }
        let (message_id, video, thumbnail) = tx.query_row(
            "DELETE FROM reels WHERE id = ?1 RETURNING message_id, video_path, thumbnail_path",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )?;
        deleted.count += 1;
        deleted.ids.push(id);
        deleted.files.extend(
            [video, thumbnail]
                .into_iter()
                .flatten()
                .filter(|f| !f.is_empty()),
        );
        messages.insert(message_id);
    }
    let mut purged = 0;
    for message_id in &messages {
        purged += purge_message(tx, message_id)?;
    }
    if deleted.count > 0 {
        prune_geocode_cache(tx)?;
    }
    Ok((deleted, purged))
}

/// Makes `places` the reel's places. A place with the same name and city as before
/// keeps its id and geocoding result.
fn replace_places(
    tx: &Transaction<'_>,
    reel_id: i64,
    places: &[ExtractedPlace],
) -> anyhow::Result<()> {
    let mut old: Vec<(i64, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT id, name_fold, city_fold FROM places WHERE reel_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([reel_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    let mut seen = HashSet::new();
    let mut position = 0i64;
    for place in places {
        let Some(name) = clean(Some(&place.name)) else {
            continue;
        };
        let city = clean(place.city.as_deref());
        let country = clean(place.country.as_deref());
        let name_fold = text::fold(&name);
        let city_fold = text::fold(city.as_deref().unwrap_or_default());
        let country_fold = text::fold(country.as_deref().unwrap_or_default());
        if name_fold.is_empty() || !seen.insert((name_fold.clone(), city_fold.clone())) {
            continue;
        }
        let kept = old
            .iter()
            .position(|(_, n, c)| *n == name_fold && *c == city_fold)
            .map(|i| old.swap_remove(i).0);
        if let Some(id) = kept {
            tx.execute(
                "UPDATE places SET position = ?2, name = ?3, city = ?4, country = ?5,
                        country_fold = ?6 WHERE id = ?1",
                params![id, position, name, city, country, country_fold],
            )?;
        } else {
            tx.execute(
                "INSERT INTO places (reel_id, position, name, city, country,
                                     name_fold, city_fold, country_fold)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    reel_id,
                    position,
                    name,
                    city,
                    country,
                    name_fold,
                    city_fold,
                    country_fold
                ],
            )?;
        }
        position += 1;
        if seen.len() == MAX_PLACES {
            break;
        }
    }
    for (id, _, _) in old {
        tx.execute("DELETE FROM places WHERE id = ?1", [id])?;
    }
    Ok(())
}

/// Rewrites the search row of one reel. Call after any change to its text or places.
fn reindex(tx: &Transaction<'_>, reel_id: i64) -> anyhow::Result<()> {
    let Some(reel) = load_reel(tx, reel_id)? else {
        return Ok(());
    };
    let places = reel
        .places
        .iter()
        .flat_map(|p| {
            [
                Some(p.name.as_str()),
                p.city.as_deref(),
                p.country.as_deref(),
            ]
        })
        .flatten()
        .collect::<Vec<_>>()
        .join("\n");
    tx.execute("DELETE FROM reels_fts WHERE rowid = ?1", [reel_id])?;
    tx.execute(
        "INSERT INTO reels_fts (rowid, caption, note, transcript, summary, tags, keywords, places)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            reel_id,
            text::searchable(&reel.caption),
            text::searchable(&reel.note),
            text::searchable(&reel.transcript),
            text::searchable(&format!("{}\n{}", reel.title, reel.summary)),
            text::searchable(&reel.tags.join("\n")),
            text::searchable(&reel.keywords.join("\n")),
            text::searchable(&places),
        ],
    )?;
    Ok(())
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

fn clean(s: Option<&str>) -> Option<String> {
    non_empty(s).map(|s| truncate(s, MAX_TERM).to_string())
}

fn clean_terms(terms: &[String], max: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    terms
        .iter()
        .filter_map(|t| clean(Some(t)))
        .filter(|t| seen.insert(text::fold(t)))
        .take(max)
        .collect()
}

/// Splits a location into columns; anything off the globe counts as not found.
fn coordinates(location: Option<(f64, f64)>) -> (Option<f64>, Option<f64>) {
    location
        .filter(|(lat, lon)| (-90.0..=90.0).contains(lat) && (-180.0..=180.0).contains(lon))
        .unzip()
}
