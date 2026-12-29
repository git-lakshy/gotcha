//! The tables.

use anyhow::bail;
use rusqlite::{Connection, TransactionBehavior};

// AUTOINCREMENT everywhere: a worker may still hold the id of a deleted reel, job or
// place, and a reused id would let it write into somebody else's row.
const V1: &str = r#"
CREATE TABLE reels (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    sender_id        TEXT NOT NULL,
    message_id       TEXT NOT NULL,
    attachment_index INTEGER NOT NULL,
    reel_video_id    TEXT,
    source_url       TEXT,
    caption          TEXT NOT NULL DEFAULT '',
    note             TEXT NOT NULL DEFAULT '',
    transcript       TEXT NOT NULL DEFAULT '',
    title            TEXT NOT NULL DEFAULT '',
    summary          TEXT NOT NULL DEFAULT '',
    category         TEXT NOT NULL DEFAULT 'other',
    category_locked  INTEGER NOT NULL DEFAULT 0,
    tags             TEXT NOT NULL DEFAULT '[]',
    keywords         TEXT NOT NULL DEFAULT '[]',
    thumbnail_path   TEXT,
    video_path       TEXT,
    status           TEXT NOT NULL DEFAULT 'pending',
    -- Set while the sender has not yet been told what became of the reel.
    needs_notify     INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL,
    UNIQUE (sender_id, message_id, attachment_index)
);
-- Each sender has a library of their own, so a reel is only a duplicate within one.
CREATE UNIQUE INDEX reels_video_id ON reels (sender_id, reel_video_id)
    WHERE reel_video_id IS NOT NULL;
CREATE UNIQUE INDEX reels_source_url ON reels (sender_id, source_url)
    WHERE source_url IS NOT NULL;
CREATE INDEX reels_newest ON reels (created_at DESC, id DESC);
CREATE INDEX reels_category ON reels (category, created_at DESC, id DESC);

CREATE TABLE places (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    reel_id      INTEGER NOT NULL REFERENCES reels (id) ON DELETE CASCADE,
    position     INTEGER NOT NULL,
    name         TEXT NOT NULL,
    city         TEXT,
    country      TEXT,
    -- Lowercased in Rust: SQLite only folds ASCII.
    name_fold    TEXT NOT NULL,
    city_fold    TEXT NOT NULL,
    country_fold TEXT NOT NULL
);
CREATE INDEX places_reel ON places (reel_id);

CREATE TABLE jobs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    reel_id     INTEGER NOT NULL UNIQUE REFERENCES reels (id) ON DELETE CASCADE,
    attempts    INTEGER NOT NULL DEFAULT 0,
    run_at      INTEGER NOT NULL DEFAULT 0,
    lease_until INTEGER,
    -- Which process holds the lease, so that a dead one's can be taken over at once.
    lease_owner TEXT,
    last_error  TEXT
);

-- Every message that refers to a reel, with the words it added: unsending one of
-- several shares keeps the reel, and deleting it purges all of them.
CREATE TABLE reel_messages (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    reel_id    INTEGER NOT NULL REFERENCES reels (id) ON DELETE CASCADE,
    sender_id  TEXT NOT NULL,
    message_id TEXT NOT NULL,
    note       TEXT NOT NULL DEFAULT '',
    UNIQUE (reel_id, sender_id, message_id)
);
CREATE INDEX reel_messages_message ON reel_messages (sender_id, message_id);

-- Everyone let in by writing to the bot.
CREATE TABLE people (sender_id TEXT PRIMARY KEY, joined_at INTEGER NOT NULL);
CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);

-- M* keeps vowel signs and viramas inside words; without it Devanagari and other
-- scripts are split at every mark.
CREATE VIRTUAL TABLE reels_fts USING fts5 (
    caption, note, transcript, summary, tags, keywords, places,
    tokenize = "unicode61 remove_diacritics 2 categories 'L* M* N* Co'",
    prefix = '2 3'
);
INSERT INTO reels_fts (reels_fts, rank) VALUES ('secure-delete', 1);
CREATE TRIGGER reels_fts_delete AFTER DELETE ON reels BEGIN
    DELETE FROM reels_fts WHERE rowid = old.id;
END;
CREATE VIRTUAL TABLE reels_vocab USING fts5vocab(reels_fts, 'row');
"#;

/// To change the tables, add a step here; never edit a released one.
const MIGRATIONS: &[&str] = &[V1];

pub(super) fn migrate(conn: &mut Connection) -> anyhow::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let version = usize::try_from(version)?;
    if version > MIGRATIONS.len() {
        bail!("database schema version {version} is newer than this program");
    }
    if version < MIGRATIONS.len() {
        for sql in MIGRATIONS.iter().skip(version) {
            tx.execute_batch(sql)?;
        }
        tx.pragma_update(None, "user_version", i64::try_from(MIGRATIONS.len())?)?;
    }
    tx.commit()?;
    Ok(())
}
