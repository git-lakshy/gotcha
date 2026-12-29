//! Who uses the bot, and how much they saved today.

use rusqlite::{Connection, OptionalExtension, params};

use super::{
    Db,
    kv::put_pairs,
    query_ids,
    reels::{Deleted, delete_reels},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Joined {
    Now,
    Before,
    /// There is no room for another person.
    Full,
}

impl Db {
    /// Lets a person in who has not written before, unless `most` people are in.
    pub fn join(&self, sender_id: &str, now: i64, most: u32) -> anyhow::Result<Joined> {
        self.write(|tx| {
            if is_in(tx, sender_id)? {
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

    pub fn has_joined(&self, sender_id: &str) -> anyhow::Result<bool> {
        Ok(is_in(&self.lock(), sender_id)?)
    }

    pub fn joined_at(&self, sender_id: &str) -> anyhow::Result<Option<i64>> {
        let sql = "SELECT joined_at FROM people WHERE sender_id = ?1";
        let at = self.lock().query_row(sql, [sender_id], |r| r.get(0));
        Ok(at.optional()?)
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

    /// Deletes everything kept about one person. The caller removes the files.
    pub fn forget(&self, sender_id: &str) -> anyhow::Result<Deleted> {
        let deleted = self.write(|tx| {
            let ids = query_ids(tx, "SELECT id FROM reels WHERE sender_id = ?1", [sender_id])?;
            let deleted = delete_reels(tx, &ids)?;
            for key in [quota_key(sender_id), list_key(sender_id)] {
                tx.execute("DELETE FROM kv WHERE key = ?1", [key])?;
            }
            tx.execute("DELETE FROM people WHERE sender_id = ?1", [sender_id])?;
            Ok(deleted)
        })?;
        // Also without a reel: their list and count are gone from the file.
        self.flush_deleted(1);
        Ok(deleted)
    }
}

fn is_in(conn: &Connection, sender_id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM people WHERE sender_id = ?1)",
        [sender_id],
        |r| r.get(0),
    )
}

/// Where the ids of the list a person was sent last are kept.
pub fn list_key(sender_id: &str) -> String {
    format!("list:{sender_id}")
}

fn quota_key(sender_id: &str) -> String {
    format!("quota:{sender_id}")
}
