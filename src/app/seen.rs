//! Which webhook messages have been handled, so that redeliveries (Meta retries
//! for up to 36 hours) neither reply twice nor repeat a command.
//!
//! The record lives in the key-value table and is bounded: 256 keys, each a
//! first-in first-out list of 32 fingerprints, so 8192 messages at most. An
//! entry is only forgotten after 32 newer ones land under the same key, which
//! for one person's messages is months.

use sha2::{Digest, Sha256};

use crate::db::Db;

const PER_KEY: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    key: String,
    hash: String,
}

impl Fingerprint {
    pub fn new(parts: &[&str]) -> Self {
        let mut hasher = Sha256::new();
        for part in parts {
            // The length keeps ("ab", "c") and ("a", "bc") apart.
            hasher.update((part.len() as u64).to_le_bytes());
            hasher.update(part.as_bytes());
        }
        let hex = hex::encode(hasher.finalize());
        Self {
            key: format!("seen:{}", crate::types::truncate(&hex, 2)),
            hash: crate::types::truncate(&hex, 32).to_string(),
        }
    }
}

fn entries(db: &Db, print: &Fingerprint) -> anyhow::Result<Vec<String>> {
    Ok(db
        .kv_get(&print.key)?
        .unwrap_or_default()
        .split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect())
}

pub fn contains(db: &Db, print: &Fingerprint) -> anyhow::Result<bool> {
    Ok(entries(db, print)?.contains(&print.hash))
}

pub fn insert(db: &Db, print: &Fingerprint) -> anyhow::Result<()> {
    let mut list = entries(db, print)?;
    if list.contains(&print.hash) {
        return Ok(());
    }
    list.push(print.hash.clone());
    let skip = list.len().saturating_sub(PER_KEY);
    let kept: Vec<String> = list.into_iter().skip(skip).collect();
    db.kv_set(&print.key, &kept.join(","))
}

pub fn remove(db: &Db, print: &Fingerprint) -> anyhow::Result<()> {
    let mut list = entries(db, print)?;
    list.retain(|h| h != &print.hash);
    db.kv_set(&print.key, &list.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_separate_their_parts() {
        assert_ne!(
            Fingerprint::new(&["ab", "c"]),
            Fingerprint::new(&["a", "bc"])
        );
        assert_eq!(Fingerprint::new(&["a"]), Fingerprint::new(&["a"]));
        let print = Fingerprint::new(&["x"]);
        assert_eq!(print.key.len(), "seen:00".len());
        assert_eq!(print.hash.len(), 32);
    }
}
