//! Reels: storing them, finding them by category or place, and deleting them.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::{
    Db, MAX_LIMIT, MAX_TERM,
    jobs::queue,
    places::{prune_geocode_cache, replace_places},
    query_ids, text,
};
use crate::types::{Category, Extraction, NewReel, Place, Reel, ReelStatus, now, truncate};

// Generous bounds that only stop a runaway model or client from bloating the database.
pub(super) const MAX_TEXT: usize = 16 * 1024;
pub(super) const MAX_TRANSCRIPT: usize = 200 * 1024;
const MAX_NOTE: usize = 4000;
pub(super) const MAX_TAGS: usize = 64;
const MAX_KEYWORDS: usize = 128;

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

impl InsertOutcome {
    pub fn id(self) -> i64 {
        match self {
            Self::Inserted(id) | Self::Duplicate(id) | Self::Updated(id) | Self::NoteFull(id) => id,
        }
    }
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

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Stats {
    pub total: u64,
    pub pending: u64,
    pub failed: u64,
    pub by_category: Vec<(Category, u64)>,
    pub places: u64,
}

impl Db {
    /// Stores a reel, or recognises it and records that this message refers to
    /// it too, adding any new words.
    pub fn insert_reel(&self, reel: &NewReel) -> anyhow::Result<InsertOutcome> {
        self.write(|tx| insert(tx, reel))
    }

    pub fn get_reel(&self, id: i64) -> anyhow::Result<Option<Reel>> {
        let reel = load_reel(&self.lock(), id)?;
        Ok(reel.filter(|r| self.only().is_none_or(|s| r.sender_id == s)))
    }

    /// The one that a person calls by this number, so only in a library of somebody's.
    pub fn numbered(&self, number: i64) -> anyhow::Result<Option<Reel>> {
        let conn = self.lock();
        let ids = query_ids(
            &conn,
            "SELECT id FROM reels WHERE number = ?1 AND sender_id = ?2",
            params![number, self.only()],
        )?;
        Ok(load_reels(&conn, &ids)?.pop())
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

    /// The folders beside [`Category::ALL`] that hold something, by name.
    pub fn own_folders(&self) -> anyhow::Result<Vec<Category>> {
        own(&self.lock(), self.only())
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
        for category in Category::ALL.into_iter().chain(own(&conn, self.only())?) {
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

    pub fn delete_reel(&self, id: i64) -> anyhow::Result<Deleted> {
        let deleted = self.write(|tx| {
            let ids = query_ids(
                tx,
                "SELECT id FROM reels WHERE id = ?1 AND (?2 IS NULL OR sender_id = ?2)",
                params![id, self.only()],
            )?;
            delete_reels(tx, &ids)
        })?;
        self.flush_deleted(deleted.count);
        Ok(deleted)
    }

    /// Takes back one message: the words it added go, and so does a reel that no
    /// other message refers to.
    pub fn delete_by_message(&self, sender_id: &str, message_id: &str) -> anyhow::Result<Deleted> {
        let deleted = self.write(|tx| {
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
            let mut deleted = delete_reels(tx, &doomed)?;
            deleted.rewritten = rewritten;
            if rewritten > 0 {
                prune_geocode_cache(tx)?;
            }
            Ok(deleted)
        })?;
        self.flush_deleted(deleted.count + deleted.rewritten);
        Ok(deleted)
    }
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
                thumbnail_path, video_path, status, created_at, title, number
           FROM reels WHERE id = ?1",
    )?;
    let reel = stmt
        .query_row([id], |r| {
            Ok(Reel {
                id: r.get(0)?,
                number: r.get(18)?,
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

fn own(conn: &Connection, only: Option<&str>) -> anyhow::Result<Vec<Category>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT category FROM reels WHERE ?1 IS NULL OR sender_id = ?1 ORDER BY category",
    )?;
    let names = stmt.query_map([only], |r| r.get::<_, String>(0))?;
    let mut found = Vec::new();
    for name in names {
        let folder = stored(&name?);
        if matches!(folder, Category::Own(_)) {
            found.push(folder);
        }
    }
    Ok(found)
}

fn stored(name: &str) -> Category {
    Category::own(name).unwrap_or(Category::Other)
}

pub(super) fn category_column(row: &Row<'_>, index: usize) -> rusqlite::Result<Category> {
    Ok(stored(&row.get::<_, String>(index)?))
}

fn list_column(row: &Row<'_>, index: usize) -> rusqlite::Result<Vec<String>> {
    let json: String = row.get(index)?;
    serde_json::from_str(&json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(e))
    })
}

pub(super) fn insert(tx: &Transaction<'_>, reel: &NewReel) -> anyhow::Result<InsertOutcome> {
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

/// Deletes reels, with everything that refers to them, and their cached places.
pub(super) fn delete_reels(tx: &Transaction<'_>, ids: &[i64]) -> anyhow::Result<Deleted> {
    let mut deleted = Deleted::default();
    for &id in ids {
        let files: [Option<String>; 2] = tx.query_row(
            "DELETE FROM reels WHERE id = ?1 RETURNING video_path, thumbnail_path",
            [id],
            |r| Ok([r.get(0)?, r.get(1)?]),
        )?;
        deleted.count += 1;
        deleted.ids.push(id);
        deleted
            .files
            .extend(files.into_iter().flatten().filter(|f| !f.is_empty()));
    }
    if deleted.count > 0 {
        prune_geocode_cache(tx)?;
    }
    Ok(deleted)
}

/// Rewrites the search row of one reel. Call after any change to its text or places.
pub(super) fn reindex(tx: &Transaction<'_>, reel_id: i64) -> anyhow::Result<()> {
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

pub(super) fn non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

pub(super) fn clean(s: Option<&str>) -> Option<String> {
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
