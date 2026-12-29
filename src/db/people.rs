//! Who uses the bot.

use rusqlite::params;

use super::{
    Db, query_ids,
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

    /// Whether this person was let in without being listed.
    pub fn has_joined(&self, sender_id: &str) -> anyhow::Result<bool> {
        let joined = self.lock().query_row(
            "SELECT EXISTS (SELECT 1 FROM people WHERE sender_id = ?1)",
            [sender_id],
            |r| r.get(0),
        )?;
        Ok(joined)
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

    /// Deletes everything kept about one person. The caller removes the files.
    pub fn forget(&self, sender_id: &str) -> anyhow::Result<Deleted> {
        let deleted = self.write(|tx| {
            let ids = query_ids(tx, "SELECT id FROM reels WHERE sender_id = ?1", [sender_id])?;
            let deleted = delete_reels(tx, &ids)?;
            tx.execute("DELETE FROM kv WHERE key = ?1", [list_key(sender_id)])?;
            tx.execute("DELETE FROM people WHERE sender_id = ?1", [sender_id])?;
            Ok(deleted)
        })?;
        // Also without a reel: their list is gone from the file.
        self.flush_deleted(1);
        Ok(deleted)
    }
}

/// Where the ids of the list a person was sent last are kept.
pub fn list_key(sender_id: &str) -> String {
    format!("list:{sender_id}")
}
