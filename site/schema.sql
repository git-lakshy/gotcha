CREATE TABLE IF NOT EXISTS waitlist (
  contact TEXT PRIMARY KEY,
  added_at INTEGER NOT NULL,
  -- Usernames never hold an @.
  kind TEXT GENERATED ALWAYS AS (CASE WHEN instr(contact, '@') THEN 'email' ELSE 'instagram' END) VIRTUAL
);
