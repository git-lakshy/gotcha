use anyhow::bail;
use rusqlite::{Connection, TransactionBehavior};

// AUTOINCREMENT everywhere: a worker may still hold the id of a deleted reel, job or
// place, and a reused id would let it write into somebody else's row.
pub(super) const V1: &str = r#"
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
    summary          TEXT NOT NULL DEFAULT '',
    category         TEXT NOT NULL DEFAULT 'other',
    category_locked  INTEGER NOT NULL DEFAULT 0,
    tags             TEXT NOT NULL DEFAULT '[]',
    keywords         TEXT NOT NULL DEFAULT '[]',
    thumbnail_path   TEXT,
    video_path       TEXT,
    status           TEXT NOT NULL DEFAULT 'pending',
    created_at       INTEGER NOT NULL,
    UNIQUE (sender_id, message_id, attachment_index)
);
CREATE UNIQUE INDEX reels_video_id ON reels (reel_video_id) WHERE reel_video_id IS NOT NULL;
CREATE UNIQUE INDEX reels_source_url ON reels (source_url) WHERE source_url IS NOT NULL;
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
    country_fold TEXT NOT NULL,
    lat          REAL,
    lon          REAL,
    geocoded     INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX places_reel ON places (reel_id);
CREATE INDEX places_pending ON places (id) WHERE geocoded = 0;

CREATE TABLE jobs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    reel_id     INTEGER NOT NULL UNIQUE REFERENCES reels (id) ON DELETE CASCADE,
    attempts    INTEGER NOT NULL DEFAULT 0,
    run_at      INTEGER NOT NULL DEFAULT 0,
    lease_until INTEGER,
    last_error  TEXT
);

CREATE TABLE geocode_cache (query TEXT PRIMARY KEY, lat REAL, lon REAL);
CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE raw_events (id INTEGER PRIMARY KEY, received_at INTEGER NOT NULL, body BLOB NOT NULL);
CREATE INDEX raw_events_received ON raw_events (received_at);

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
"#;

const V2: &str = r#"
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
INSERT INTO reel_messages (reel_id, sender_id, message_id, note)
    SELECT id, sender_id, message_id, note FROM reels;
-- Set while the sender has not yet been told what became of the reel.
ALTER TABLE reels ADD COLUMN needs_notify INTEGER NOT NULL DEFAULT 0;
UPDATE reels SET needs_notify = 1 WHERE status = 'pending';
-- Which process holds a lease, so that a dead one's can be taken over at once.
ALTER TABLE jobs ADD COLUMN lease_owner TEXT;
CREATE VIRTUAL TABLE reels_vocab USING fts5vocab(reels_fts, 'row');
"#;

const V3: &str = "
CREATE TABLE waitlist (contact TEXT PRIMARY KEY, added_at INTEGER NOT NULL);
";

// Each sender has a library of their own, so a reel is only a duplicate within one.
const V4: &str = "
DROP INDEX reels_video_id;
DROP INDEX reels_source_url;
CREATE UNIQUE INDEX reels_video_id ON reels (sender_id, reel_video_id)
    WHERE reel_video_id IS NOT NULL;
CREATE UNIQUE INDEX reels_source_url ON reels (sender_id, source_url)
    WHERE source_url IS NOT NULL;
";

// Everyone who has written to the bot. The first message is the sign-up.
const V5: &str = "
CREATE TABLE people (sender_id TEXT PRIMARY KEY, joined_at INTEGER NOT NULL);
INSERT INTO people (sender_id, joined_at)
    SELECT sender_id, MIN(created_at) FROM reels WHERE sender_id != 'cli' GROUP BY sender_id;
";

const V6: &str = "ALTER TABLE reels ADD COLUMN title TEXT NOT NULL DEFAULT '';";

// Copies of messages that nothing read, and a waitlist the public site keeps.
const V7: &str = "DROP TABLE raw_events; DROP TABLE waitlist;";

// What a person calls a reel of theirs: every library counts from 1. Ids stay global.
const V8: &str = "
ALTER TABLE reels ADD COLUMN number INTEGER NOT NULL DEFAULT 0;
UPDATE reels SET number =
    (SELECT count(*) FROM reels r WHERE r.sender_id = reels.sender_id AND r.id <= reels.id);
CREATE UNIQUE INDEX reels_number ON reels (sender_id, number);
CREATE TRIGGER reels_number_next AFTER INSERT ON reels BEGIN
    UPDATE reels SET number =
        1 + (SELECT max(number) FROM reels WHERE sender_id = new.sender_id)
     WHERE id = new.id;
END;
";

/// Append only; never edit a released entry.
const MIGRATIONS: &[&str] = &[V1, V2, V3, V4, V5, V6, V7, V8];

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
