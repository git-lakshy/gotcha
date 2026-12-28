//! The queue of reels to process. A job is leased to one process at a time.

use std::{collections::HashSet, sync::PoisonError};

use anyhow::Context;
use rusqlite::{OptionalExtension, Transaction, params};

use super::{
    Db,
    reels::{InsertOutcome, insert, reindex},
};
use crate::types::{NewReel, truncate};

/// The error of a job that only waits for a new allowance.
const PUT_OFF: &str = "put off";
const MAX_ERROR: usize = 2000;

#[derive(Debug, Clone, Copy)]
pub struct Job {
    pub id: i64,
    pub reel_id: i64,
    /// Counts this claim, so the first run sees 1.
    pub attempts: u32,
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

impl Db {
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

    /// Takes a due job and leases it, passing over reels that are `busy`. People take
    /// turns, each with their oldest reel, so that one who shares fifty does not hold
    /// up another who shares one. An expired lease, or one held by a process that has
    /// gone, makes a job due again.
    pub fn claim_job(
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
                let waiting = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM jobs j JOIN reels r ON r.id = j.reel_id
                                     WHERE j.id = ?1 AND r.needs_notify)",
                    [job_id],
                    |r| r.get(0),
                )?;
                Ok(Closed {
                    existed: changed > 0,
                    notify: waiting,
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

    /// Leaves a job until `run_at` without counting this attempt. True if its sender is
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
}

/// A new job id, so a worker still running the old job cannot complete or fail
/// this one.
fn replace_job(tx: &Transaction<'_>, reel_id: i64) -> anyhow::Result<()> {
    tx.execute("DELETE FROM jobs WHERE reel_id = ?1", [reel_id])?;
    tx.execute("INSERT INTO jobs (reel_id) VALUES (?1)", [reel_id])?;
    Ok(())
}

pub(super) fn queue(tx: &Transaction<'_>, reel_id: i64) -> anyhow::Result<bool> {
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
