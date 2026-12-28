//! Single values that need no table of their own.

use rusqlite::{OptionalExtension, Transaction, params};

use super::Db;

impl Db {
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
}

pub(super) fn put_pairs(tx: &Transaction<'_>, pairs: &[(&str, &str)]) -> anyhow::Result<()> {
    for (key, value) in pairs {
        tx.execute(
            "INSERT INTO kv (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
    }
    Ok(())
}
