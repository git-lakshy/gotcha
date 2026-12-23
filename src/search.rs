//! Full-text search. Owned by the storage builder.
//!
//! User text never reaches FTS5 as syntax: it is cut into words made of letters,
//! marks and digits only, and each word is quoted.
//!
//! When nothing matches, misspelt words are corrected against the words that are
//! actually indexed.

use std::cmp::Reverse;

use rusqlite::{Connection, params};

use crate::{
    db::{Db, MAX_LIMIT, load_reels, query_ids, text::searchable},
    types::{Category, Reel, truncate},
};

#[derive(Debug, Clone, Default)]
pub struct SearchQuery<'a> {
    /// Raw user text; any characters are allowed.
    pub text: &'a str,
    pub category: Option<Category>,
}

impl Db {
    /// Best matches first. Matches words and word prefixes, preferring reels that
    /// match all words and falling back to any word. Ignores filler words such as
    /// "show me". A category name in the text narrows the results to that category.
    /// If none of the words is found, close spellings are tried instead.
    pub fn search(&self, query: &SearchQuery<'_>, limit: u32) -> anyhow::Result<Vec<Reel>> {
        let limit = limit.min(MAX_LIMIT);
        let parsed = Parsed::new(query);
        let conn = self.lock();
        let mut ids = find(&conn, &parsed, query.category, limit)?;
        // Only words found nowhere are touched, so "chowmien delhi" is mended
        // even though "delhi" already matches.
        if let Some(corrected) = correct(&conn, &parsed, query.category)? {
            let retry = find(&conn, &corrected, query.category, limit)?;
            if !retry.is_empty() {
                ids = retry;
            }
        }
        load_reels(&conn, &ids)
    }
}

const MAX_QUERY_BYTES: usize = 2000;
const MAX_WORDS: usize = 16;
const MAX_WORD_CHARS: usize = 64;
/// Bounds on spelling correction: words tried, and indexed words looked at.
const MAX_CORRECTIONS: usize = 4;
const MAX_VOCABULARY: u32 = 100_000;
/// Shorter words are one edit away from too many others.
const MIN_CORRECTABLE: usize = 4;
/// Long words may be two edits out.
const LONG_WORD: usize = 8;

/// Words that say how to search, not what for.
const FILLER: &[&str] = &[
    "a",
    "about",
    "all",
    "am",
    "an",
    "and",
    "any",
    "are",
    "at",
    "be",
    "best",
    "by",
    "can",
    "could",
    "did",
    "do",
    "does",
    "eat",
    "everything",
    "find",
    "for",
    "from",
    "get",
    "give",
    "go",
    "good",
    "had",
    "has",
    "have",
    "how",
    "i",
    "in",
    "is",
    "it",
    "list",
    "look",
    "looking",
    "me",
    "my",
    "near",
    "need",
    "nice",
    "not",
    "of",
    "on",
    "or",
    "place",
    "places",
    "please",
    "pls",
    "plz",
    "post",
    "posts",
    "reel",
    "reels",
    "related",
    "save",
    "saved",
    "search",
    "see",
    "show",
    "some",
    "spot",
    "spots",
    "that",
    "the",
    "there",
    "these",
    "this",
    "those",
    "to",
    "top",
    "try",
    "video",
    "videos",
    "visit",
    "want",
    "was",
    "what",
    "where",
    "which",
    "who",
    "with",
    "you",
    "your",
];

/// Hindi and Hinglish glue. Unlike English filler it is never searched for on
/// its own: "ke" is in nearly every caption.
const PARTICLES: &[&str] = &[
    "aur",
    "dikhao",
    "hai",
    "ka",
    "kahan",
    "ke",
    "ki",
    "ko",
    "mein",
    "mujhe",
    "se",
    "wala",
    "wale",
    "wali",
    "और",
    "कहां",
    "कहाँ",
    "का",
    "की",
    "के",
    "को",
    "दिखाइए",
    "दिखाओ",
    "मुझे",
    "में",
    "वाला",
    "वाली",
    "वाले",
    "से",
    "है",
];

/// Filler that on its own asks to see everything.
const BROWSE: &[&str] = &["all", "everything", "reel", "reels", "saved"];

/// Two names for one city. People type either, and so do captions.
const CITY_NAMES: &[(&str, &str)] = &[
    ("bengaluru", "bangalore"),
    ("chennai", "madras"),
    ("gurugram", "gurgaon"),
    ("kochi", "cochin"),
    ("kolkata", "calcutta"),
    ("mumbai", "bombay"),
    ("mysuru", "mysore"),
    ("varanasi", "banaras"),
];

pub(crate) fn other_name(word: &str) -> Option<&'static str> {
    CITY_NAMES.iter().find_map(|&(a, b)| {
        if word == a {
            Some(b)
        } else if word == b {
            Some(a)
        } else {
            None
        }
    })
}

/// A count such as the "5" in "5 best" or "top 5": how many, not what.
fn is_count(words: &[String], at: usize) -> bool {
    let ranks = |w: Option<&String>| w.is_some_and(|w| w == "best" || w == "top");
    words.get(at).is_some_and(|w| {
        w.len() <= 2
            && w.bytes().all(|b| b.is_ascii_digit())
            && (ranks(words.get(at + 1)) || ranks(at.checked_sub(1).and_then(|i| words.get(i))))
    })
}

#[derive(Debug, Default)]
struct Parsed {
    /// Words to match against the text.
    words: Vec<String>,
    /// Category names found in the text.
    categories: Vec<Category>,
    filler: Vec<String>,
}

impl Parsed {
    fn new(query: &SearchQuery<'_>) -> Self {
        let mut parsed = Self::default();
        let words = split_words(truncate(query.text, MAX_QUERY_BYTES));
        for (at, word) in words.iter().enumerate() {
            if is_count(&words, at) {
                continue;
            }
            let word = word.clone();
            if word == "mein" && parsed.words.last().is_some_and(|w| w == "chow") {
                parsed.words.pop();
                push_unique(&mut parsed.words, "chow mein".to_string());
                continue;
            }
            if PARTICLES.contains(&word.as_str()) {
                continue;
            }
            if FILLER.contains(&word.as_str()) {
                push_unique(&mut parsed.filler, word);
                continue;
            }
            parsed.add(word, query.category);
        }
        parsed.settle();
        parsed
    }

    /// Files a word that is not filler.
    fn add(&mut self, word: String, filter: Option<Category>) {
        match (filter, Category::parse(&word)) {
            // Already applied as a filter.
            (Some(wanted), Some(named)) if wanted == named => {}
            (None, Some(named)) => {
                if !self.categories.contains(&named) {
                    self.categories.push(named);
                }
            }
            _ => push_unique(&mut self.words, word),
        }
    }

    /// "other momo stalls" is not about the Other category.
    fn settle(&mut self) {
        if !self.words.is_empty() {
            self.categories.retain(|&c| c != Category::Other);
        }
    }
}

fn push_unique(list: &mut Vec<String>, word: String) {
    if list.len() < MAX_WORDS && !list.contains(&word) {
        list.push(word);
    }
}

/// Combining marks are part of a word; `char::is_alphanumeric` misses some, such as
/// the virama in "दिल्ली".
fn is_mark(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036F}'
        | '\u{0483}'..='\u{0489}'
        | '\u{0591}'..='\u{05C7}'
        | '\u{0610}'..='\u{061A}'
        | '\u{064B}'..='\u{065F}'
        | '\u{06D6}'..='\u{06ED}'
        // Indic scripts, minus the danda punctuation and abbreviation sign.
        | '\u{0900}'..='\u{0963}'
        | '\u{0966}'..='\u{096F}'
        | '\u{0971}'..='\u{0DFF}'
        | '\u{0E31}'
        | '\u{0E34}'..='\u{0E3A}'
        | '\u{0E47}'..='\u{0E4E}'
        | '\u{1AB0}'..='\u{1AFF}'
        | '\u{1DC0}'..='\u{1DFF}'
        | '\u{3099}'..='\u{309A}'
        | '\u{FE20}'..='\u{FE2F}')
}

fn split_words(text: &str) -> Vec<String> {
    let text = searchable(text).to_lowercase();
    let is_apostrophe = |c: char| c == '\'' || c == '\u{2019}';
    let mut words = Vec::new();
    for chunk in text.split(|c: char| !(c.is_alphanumeric() || is_mark(c) || is_apostrophe(c))) {
        for (i, part) in chunk.split(is_apostrophe).enumerate() {
            // The "s" of "mom's" or the "t" of "don't".
            let suffix = i > 0 && part.chars().count() == 1;
            if !suffix && part.chars().any(char::is_alphanumeric) {
                words.push(part.chars().take(MAX_WORD_CHARS).collect());
            }
        }
    }
    words
}

/// The word and its likely English singular or plural.
fn variants(word: &str) -> Vec<String> {
    // The endings are ASCII, so words in other scripts are left as they are.
    let mut out = vec![word.to_string()];
    out.extend(other_name(word).map(str::to_string));
    let len = word.chars().count();
    if let Some(stem) = word.strip_suffix("ies").filter(|_| len > 4) {
        out.push(format!("{stem}y"));
    }
    // "potatoes" drops "es"; "shoes" must not become "sho", which is also the
    // start of "shop" and "show".
    let takes_es = len > 4
        && ["ches", "shes", "sses", "xes", "zzes", "tzes"]
            .iter()
            .any(|e| word.ends_with(e));
    if takes_es || (len > 5 && word.ends_with("oes")) {
        out.extend(word.strip_suffix("es").map(str::to_string));
    }
    if len > 3 && !word.ends_with("ss") {
        out.extend(word.strip_suffix('s').map(str::to_string));
    }
    if let Some(stem) = word
        .strip_suffix('y')
        .filter(|s| len > 3 && !s.ends_with(['a', 'e', 'o', 'u']))
    {
        out.push(format!("{stem}ies"));
    }
    out
}

/// One word as an FTS5 expression. `word` holds no quote characters.
fn expression(word: &str) -> String {
    if word == "chow mein" || word == "chowmein" {
        return "(\"chowmein\"* OR \"chow mein\"*)".to_string();
    }
    // One or two Latin letters as a prefix would match nearly everything. Other
    // scripts keep theirs: "東京" is written without spaces around it.
    if word.is_ascii() && word.len() <= 2 {
        return format!("\"{word}\"");
    }
    let forms: Vec<String> = variants(word).iter().map(|v| format!("\"{v}\"*")).collect();
    format!("({})", forms.join(" OR "))
}

fn join(words: &[String], operator: &str) -> String {
    words
        .iter()
        .map(|w| expression(w))
        .collect::<Vec<_>>()
        .join(operator)
}

fn matches_word(conn: &Connection, word: &str) -> anyhow::Result<bool> {
    let found = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM reels_fts WHERE reels_fts MATCH ?1)",
        [expression(word)],
        |r| r.get(0),
    )?;
    Ok(found)
}

/// Edits (insert, delete, replace, swap neighbours) between two words, if no
/// more than `max`.
fn distance(a: &[char], b: &[char], max: usize) -> Option<usize> {
    if a.len().abs_diff(b.len()) > max {
        return None;
    }
    let mut before: Vec<usize> = Vec::new();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, &x) in a.iter().enumerate() {
        let mut next = Vec::with_capacity(b.len() + 1);
        next.push(i + 1);
        for (j, &y) in b.iter().enumerate() {
            let replace = row.get(j)? + usize::from(x != y);
            let mut best = replace.min(row.get(j + 1)? + 1).min(next.get(j)? + 1);
            let swapped = i > 0 && j > 0 && a.get(i - 1) == Some(&y) && b.get(j - 1) == Some(&x);
            if swapped && let Some(cost) = before.get(j - 1) {
                best = best.min(cost + 1);
            }
            next.push(best);
        }
        before = std::mem::replace(&mut row, next);
    }
    row.last().copied().filter(|d| *d <= max)
}

fn same_letters(a: &[char], b: &[char]) -> bool {
    let sorted = |word: &[char]| {
        let mut letters = word.to_vec();
        letters.sort_unstable();
        letters
    };
    sorted(a) == sorted(b)
}

/// The query with each unknown word replaced by the closest indexed one. Among
/// equals, the one that starts the same way for longest wins (typos are rarer at
/// the start), then the most used. `None` if there is nothing to change.
fn correct(
    conn: &Connection,
    parsed: &Parsed,
    filter: Option<Category>,
) -> anyhow::Result<Option<Parsed>> {
    /// Fewer edits, then a longer common start, then more reels.
    type Rank = (usize, Reverse<usize>, Reverse<i64>);
    struct Unknown<'a> {
        word: &'a str,
        chars: Vec<char>,
        max: usize,
        best: Option<(Rank, String)>,
    }
    let mut unknown = Vec::new();
    for word in &parsed.words {
        let chars: Vec<char> = word.chars().collect();
        if unknown.len() < MAX_CORRECTIONS
            && chars.len() >= MIN_CORRECTABLE
            && chars.iter().all(|c| c.is_alphabetic())
            && !matches_word(conn, word)?
        {
            let max = if chars.len() >= LONG_WORD { 2 } else { 1 };
            unknown.push(Unknown {
                word,
                chars,
                max,
                best: None,
            });
        }
    }
    let lengths = unknown.iter().map(|u| (u.chars.len(), u.max));
    let (Some(shortest), Some(longest)) = (
        lengths.clone().map(|(len, max)| len - max).min(),
        lengths.map(|(len, max)| len + max).max(),
    ) else {
        return Ok(None);
    };

    let mut stmt = conn.prepare(
        "SELECT term, doc FROM reels_vocab WHERE length(term) BETWEEN ?1 AND ?2 LIMIT ?3",
    )?;
    let mut rows = stmt.query(params![shortest as i64, longest as i64, MAX_VOCABULARY])?;
    while let Some(row) = rows.next()? {
        let term: String = row.get(0)?;
        let used: i64 = row.get(1)?;
        let chars: Vec<char> = term.chars().collect();
        for u in &mut unknown {
            // Typos rarely hit the first letter: "jaipur" is not "raipur".
            if u.chars.first() != chars.first() {
                continue;
            }
            // In short words a changed letter usually makes another word
            // ("cake", "cafe"); a missing, extra or swapped one does not.
            if u.chars.len() <= MIN_CORRECTABLE
                && u.chars.len() == chars.len()
                && !same_letters(&u.chars, &chars)
            {
                continue;
            }
            let Some(d) = distance(&u.chars, &chars, u.max) else {
                continue;
            };
            let start = u.chars.iter().zip(&chars).take_while(|(a, b)| a == b);
            let rank = (d, Reverse(start.count()), Reverse(used));
            if u.best.as_ref().is_none_or(|(best, _)| rank < *best) {
                u.best = Some((rank, term.clone()));
            }
        }
    }

    if unknown.iter().all(|u| u.best.is_none()) {
        return Ok(None);
    }
    let mut corrected = Parsed {
        categories: parsed.categories.clone(),
        ..Parsed::default()
    };
    for word in &parsed.words {
        let better = unknown
            .iter()
            .find(|u| u.word == word)
            .and_then(|u| u.best.as_ref());
        match better {
            // A corrected word may turn out to name a category.
            Some((_, term)) => corrected.add(term.clone(), filter),
            None => push_unique(&mut corrected.words, word.clone()),
        }
    }
    corrected.settle();
    Ok(Some(corrected))
}

/// `,food,travel,`, or `None` when there is nothing to filter on.
fn category_set(categories: &[Category]) -> Option<String> {
    if categories.is_empty() {
        return None;
    }
    let names: Vec<&str> = categories.iter().map(|c| c.as_str()).collect();
    Some(format!(",{},", names.join(",")))
}

/// Ranked matches. With `categories`, a reel must be in one of them, or else match
/// `mention`.
fn matching(
    conn: &Connection,
    expression: &str,
    categories: Option<&str>,
    mention: Option<&str>,
    limit: u32,
) -> anyhow::Result<Vec<i64>> {
    // Column weights: caption, note, transcript, summary, tags, keywords, places.
    query_ids(
        conn,
        "SELECT r.id FROM reels_fts JOIN reels r ON r.id = reels_fts.rowid
          WHERE reels_fts MATCH ?1
            AND (?2 IS NULL
                 OR instr(?2, ',' || r.category || ',') > 0
                 OR (?3 IS NOT NULL
                     AND r.id IN (SELECT rowid FROM reels_fts WHERE reels_fts MATCH ?3)))
          ORDER BY bm25(reels_fts, 2.0, 4.0, 1.0, 5.0, 8.0, 3.0, 7.0),
                   r.created_at DESC, r.id DESC
          LIMIT ?4",
        params![expression, categories, mention, limit],
    )
}

fn newest(conn: &Connection, categories: Option<&str>, limit: u32) -> anyhow::Result<Vec<i64>> {
    query_ids(
        conn,
        "SELECT id FROM reels
          WHERE ?1 IS NULL OR instr(?1, ',' || category || ',') > 0
          ORDER BY created_at DESC, id DESC LIMIT ?2",
        params![categories, limit],
    )
}

/// All words, then any word.
fn all_then_any(
    conn: &Connection,
    words: &[String],
    categories: Option<&str>,
    limit: u32,
) -> anyhow::Result<Vec<i64>> {
    let ids = matching(conn, &join(words, " AND "), categories, None, limit)?;
    if !ids.is_empty() || words.len() < 2 {
        return Ok(ids);
    }
    matching(conn, &join(words, " OR "), categories, None, limit)
}

fn find(
    conn: &Connection,
    parsed: &Parsed,
    filter: Option<Category>,
    limit: u32,
) -> anyhow::Result<Vec<i64>> {
    let filter = filter.map(|c| category_set(&[c]).unwrap_or_default());
    let filter = filter.as_deref();
    let words = &parsed.words;
    let named = category_set(&parsed.categories);
    let named = named.as_deref();
    let names: Vec<String> = parsed
        .categories
        .iter()
        .map(|c| c.as_str().to_string())
        .collect();

    let Some(first) = words.first() else {
        if named.is_some() {
            let ids = newest(conn, named, limit)?;
            if !ids.is_empty() {
                return Ok(ids);
            }
            // Nothing is filed there; show what at least mentions it.
            return matching(conn, &join(&names, " OR "), None, None, limit);
        }
        if filter.is_some() || parsed.filler.iter().any(|w| BROWSE.contains(&w.as_str())) {
            return newest(conn, filter, limit);
        }
        // Nothing but filler, as in "the who": take it literally.
        if parsed.filler.is_empty() {
            return Ok(Vec::new());
        }
        return all_then_any(conn, &parsed.filler, None, limit);
    };

    if named.is_none() {
        return all_then_any(conn, words, filter, limit);
    }

    // A category word narrows to that category, but must not hide a reel that says
    // the word itself: "travel pillow" may well be filed under shopping. The last
    // clause is always true and only adds rank to reels that mention it.
    let mention = join(&names, " OR ");
    let ranked = format!(
        "{} AND ({mention} OR {})",
        join(words, " AND "),
        expression(first)
    );
    let ids = matching(conn, &ranked, named, Some(&mention), limit)?;
    if !ids.is_empty() {
        return Ok(ids);
    }
    // Every word somewhere else beats only some of them inside the category.
    let ids = matching(conn, &join(words, " AND "), None, None, limit)?;
    if !ids.is_empty() {
        return Ok(ids);
    }
    let ids = matching(conn, &join(words, " OR "), named, None, limit)?;
    if !ids.is_empty() {
        return Ok(ids);
    }
    let everything = format!("{} OR {mention}", join(words, " OR "));
    matching(conn, &everything, None, None, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ExtractedPlace, Extraction, NewReel};

    struct Fixture(Db, u32);

    impl Fixture {
        fn new() -> Self {
            Self(Db::open_in_memory().unwrap(), 0)
        }

        fn add(&mut self, category: Category, caption: &str) -> i64 {
            self.add_full(category, caption, &[], &[])
        }

        fn add_full(
            &mut self,
            category: Category,
            caption: &str,
            tags: &[&str],
            cities: &[&str],
        ) -> i64 {
            self.1 += 1;
            let reel = NewReel {
                sender_id: "o".into(),
                message_id: format!("m{}", self.1),
                caption: caption.into(),
                ..NewReel::default()
            };
            let crate::db::InsertOutcome::Inserted(id) = self.0.insert_reel(&reel).unwrap() else {
                panic!("duplicate");
            };
            let extraction = Extraction {
                category,
                summary: String::new(),
                tags: tags.iter().map(|t| t.to_string()).collect(),
                keywords: Vec::new(),
                places: cities
                    .iter()
                    .map(|c| ExtractedPlace {
                        name: format!("{c} corner"),
                        city: Some(c.to_string()),
                        country: None,
                    })
                    .collect(),
            };
            self.0.save_extraction(id, "", &extraction).unwrap();
            id
        }

        fn find(&self, text: &str) -> Vec<i64> {
            self.find_in(text, None)
        }

        fn find_in(&self, text: &str, category: Option<Category>) -> Vec<i64> {
            let query = SearchQuery { text, category };
            self.0
                .search(&query, 20)
                .unwrap()
                .iter()
                .map(|r| r.id)
                .collect()
        }

        fn sorted(&self, text: &str) -> Vec<i64> {
            let mut ids = self.find(text);
            ids.sort_unstable();
            ids
        }
    }

    #[test]
    fn hostile_text_never_errors() {
        let mut f = Fixture::new();
        f.add(Category::Food, "chowmein AND momos, near or not");
        let long = "word ".repeat(10_000);
        let wide = (0..500).map(|i| format!("w{i} food ")).collect::<String>();
        let inputs = [
            "",
            " ",
            "\"",
            "\"\"\"",
            "'",
            "a\"b",
            "AND",
            "OR",
            "NOT",
            "NEAR",
            "NEAR(",
            "NEAR(a b, 2)",
            "*",
            "a*",
            "-",
            "-food",
            ":",
            "caption:x",
            "nocolumn : y",
            "(",
            ")",
            "((()",
            "^",
            "+",
            "{a b}",
            "\\",
            "%",
            "_",
            ";DROP TABLE reels;--",
            "\0",
            "a\0\"b",
            "🍜",
            "❤️",
            "👨‍👩‍👧",
            "1️⃣",
            "\u{FE0F}",
            "\u{200D}",
            "\u{093F}",
            "\u{0301}",
            "Ⓐ",
            "ⓐ b",
            "ी ्",
            "दिल्ली की चाट",
            "مرحبا",
            "東京ラーメン",
            "ไก่",
            "𝓯𝓸𝓸𝓭",
            "\u{E000}",
            "\u{1FAE9}",
            "x\u{10FFFF}y",
            "’s",
            "mom's",
            "food OR travel",
            "\"food\"",
            "food*:(",
            &long,
            &wide,
        ];
        for text in inputs {
            for category in [None, Some(Category::Food)] {
                f.0.search(&SearchQuery { text, category }, 10)
                    .unwrap_or_else(|e| panic!("{text:?}: {e}"));
            }
        }
        // Every single character of the first two planes, in chunks.
        let all: Vec<char> = (0..0x2_0000u32).filter_map(char::from_u32).collect();
        for chunk in all.chunks(16) {
            let spaced: String = chunk.iter().flat_map(|&c| [c, ' ']).collect();
            let joined: String = chunk.iter().collect();
            for text in [spaced.as_str(), joined.as_str()] {
                f.0.search(
                    &SearchQuery {
                        text,
                        category: None,
                    },
                    1,
                )
                .unwrap_or_else(|e| panic!("{text:?}: {e}"));
            }
        }
    }

    #[test]
    fn operators_are_plain_words() {
        let mut f = Fixture::new();
        let a = f.add(Category::Food, "chowmein stall");
        f.add(Category::Tech, "keyboard");
        assert_eq!(f.find("chowmein NOT stall"), [a]);
        assert_eq!(f.find("\"chowmein\" *"), [a]);
        assert_eq!(f.find("-chowmein"), [a]);
        assert_eq!(f.find("caption:chowmein"), [a]);
    }

    #[test]
    fn prefix_plural_and_diacritics() {
        let mut f = Fixture::new();
        let a = f.add(Category::Food, "Bakeries with brownies, dishes and a café");
        let b = f.add(Category::Travel, "beach bakery, one dish, crème brûlée");
        let c = f.add(Category::Food, "cafe\u{301} decomposed, McDonald's");
        assert_eq!(f.sorted("bakery"), [a, b]);
        assert_eq!(f.sorted("bakeries"), [a, b]);
        assert_eq!(f.sorted("dish"), [a, b]);
        assert_eq!(f.sorted("dishes"), [a, b]);
        assert_eq!(f.find("beaches"), [b]);
        assert_eq!(f.find("brownie"), [a]);
        assert_eq!(f.find("brow"), [a]);
        assert_eq!(f.sorted("cafe"), [a, c]);
        assert_eq!(f.sorted("CAFÉS"), [a, c]);
        assert_eq!(f.find("creme brulee"), [b]);
        assert_eq!(f.find("mcdonalds"), [c]);
        assert_eq!(f.find("McDonald’s"), [c]);
    }

    #[test]
    fn devanagari_and_other_scripts_match_as_whole_words() {
        let mut f = Fixture::new();
        let a = f.add(Category::Food, "दिल्ली की मशहूर चाट, बहुत बढ़िया।");
        let b = f.add(Category::Travel, "दाल और ज\u{93C}रूरी सामान 🏔️");
        let c = f.add(Category::Travel, "東京ラーメン Москва");
        assert_eq!(f.find("दिल्ली"), [a]);
        assert_eq!(f.find("चाट"), [a]);
        assert_eq!(f.find("बढ़िया"), [a]);
        assert_eq!(f.find("दिल"), [a]);
        assert_eq!(f.find("मुझे दिल्ली की चाट दिखाओ"), [a]);
        // Were marks separators, "दल" would match both through the letter द.
        assert!(f.find("दल").is_empty());
        assert!(f.find("दीली").is_empty());
        assert_eq!(f.find("दाल"), [b]);
        // Precomposed and decomposed nukta are the same word.
        assert_eq!(f.find("\u{95B}रूरी"), [b]);
        assert_eq!(f.find("東京"), [c]);
        assert_eq!(f.find("москва"), [c]);
    }

    #[test]
    fn invisible_characters_do_not_split_words() {
        let mut f = Fixture::new();
        let a = f.add(Category::Food, "bir\u{AD}yani क\u{94D}\u{200D}ष ❤️");
        assert_eq!(f.find("biryani"), [a]);
        assert_eq!(f.find("क्ष"), [a]);
        assert!(f.find("\u{FE0F}").is_empty());
    }

    #[test]
    fn all_words_first_then_any() {
        let mut f = Fixture::new();
        let both = f.add_full(Category::Food, "chowmein", &[], &["Delhi"]);
        let dish = f.add_full(Category::Food, "chowmein", &[], &["Pune"]);
        let city = f.add_full(Category::Food, "momos", &[], &["Delhi"]);
        assert_eq!(f.find("find chowmein places in delhi"), [both]);
        assert_eq!(f.find("Show me CHOWMEIN spots, Delhi!"), [both]);
        let mut any = f.find("chowmein jaipur");
        any.sort_unstable();
        assert_eq!(any, [both, dish]);
        assert_eq!(f.sorted("momos pune"), [dish, city]);
        assert!(f.find("sushi").is_empty());
    }

    #[test]
    fn category_only_queries_list_newest_first() {
        let mut f = Fixture::new();
        let a = f.add(Category::Food, "one");
        let t = f.add(Category::Travel, "food on a train");
        let b = f.add(Category::Food, "two");
        for text in [
            "food",
            "FOOD",
            "show me some food reels",
            "my food videos please",
        ] {
            assert_eq!(f.find(text), [b, a], "{text}");
        }
        assert_eq!(f.find("travel"), [t]);
        assert_eq!(f.find("food travel"), [b, t, a]);
        // Nothing filed under fitness, so mentions are better than nothing.
        let m = f.add(Category::Other, "fitness tracker");
        assert_eq!(f.find("fitness"), [m]);
        assert!(f.find("learning").is_empty());
    }

    #[test]
    fn a_category_word_narrows_without_hiding_mentions() {
        let mut f = Fixture::new();
        let pillow = f.add(Category::Shopping, "best travel pillow");
        let hotel = f.add(Category::Travel, "hotel with a pillow menu");
        let sofa = f.add(Category::Shopping, "pillow for the sofa");
        let ids = f.find("travel pillow");
        assert_eq!(ids, [pillow, hotel]);
        assert!(!ids.contains(&sofa));

        let delhi = f.add_full(Category::Food, "parathas", &[], &["Delhi"]);
        let fort = f.add_full(Category::Travel, "red fort", &[], &["Delhi"]);
        let walk = f.add_full(Category::Travel, "old delhi food walk", &[], &[]);
        let ids = f.find("show me food reels from delhi");
        assert!(ids.contains(&delhi) && ids.contains(&walk) && !ids.contains(&fort));
        assert_eq!(
            f.find("travel parathas"),
            [delhi],
            "falls back past the category"
        );
    }

    #[test]
    fn narrowing_and_fallback_within_category() {
        let mut f = Fixture::new();
        let food = f.add(Category::Food, "ramen bar");
        f.add(Category::Travel, "ramen museum");
        assert_eq!(f.find("food ramen"), [food]);
        assert_eq!(f.find("food ramen sushi"), [food]);
    }

    #[test]
    fn explicit_category_is_a_hard_filter() {
        let mut f = Fixture::new();
        let food = f.add(Category::Food, "travel snacks in goa");
        let travel = f.add(Category::Travel, "goa beaches food");
        let food2 = f.add(Category::Food, "idli");
        let in_food = Some(Category::Food);
        assert_eq!(f.find_in("", in_food), [food2, food]);
        assert_eq!(f.find_in("food reels", in_food), [food2, food]);
        assert_eq!(f.find_in("🍜", in_food), [food2, food]);
        assert_eq!(f.find_in("goa", in_food), [food]);
        assert_eq!(f.find_in("food goa", Some(Category::Travel)), [travel]);
        assert_eq!(f.find_in("travel", in_food), [food]);
        assert!(f.find_in("idli", Some(Category::Travel)).is_empty());
        assert!(f.find_in("", Some(Category::Tech)).is_empty());
    }

    #[test]
    fn other_is_an_ordinary_word_beside_others() {
        let mut f = Fixture::new();
        let a = f.add(Category::Food, "momo stalls");
        let b = f.add(Category::Other, "random");
        assert_eq!(f.find("other momo stalls"), [a]);
        assert_eq!(f.find("other"), [b]);
        assert_eq!(f.find("show me other reels"), [b]);
    }

    #[test]
    fn filler_only_and_empty_queries() {
        let mut f = Fixture::new();
        let a = f.add(Category::Entertainment, "the who live");
        let b = f.add(Category::Food, "dosa");
        assert_eq!(f.find("show me my reels"), [b, a]);
        assert_eq!(f.find("all"), [b, a]);
        assert_eq!(f.find("the who"), [a]);
        for text in ["", "   ", "!!!", "🍜"] {
            assert!(f.find(text).is_empty(), "{text:?}");
        }
    }

    #[test]
    fn tags_and_places_outrank_transcript() {
        let mut f = Fixture::new();
        let tagged = f.add_full(Category::Food, "dinner out tonight", &["ramen"], &[]);
        let mentioned = f.add(Category::Food, "dinner out, no soup, maybe ramen later");
        assert_eq!(f.find("ramen"), [tagged, mentioned]);
    }

    #[test]
    fn a_city_is_found_by_either_name() {
        let mut f = Fixture::new();
        let old = f.add(Category::Food, "momos in Bangalore");
        let new = f.add(Category::Food, "dosa in Bengaluru");
        f.add(Category::Food, "vada pav in Bombay");
        assert_eq!(f.sorted("bengaluru"), vec![old, new]);
        assert_eq!(f.sorted("bangalore"), vec![old, new]);
        assert_eq!(f.sorted("5 best food spots in bengaluru"), vec![old, new]);
        assert_eq!(f.sorted("top 5 bangalore"), vec![old, new]);
    }

    #[test]
    fn a_number_that_is_not_a_count_is_still_searched() {
        let mut f = Fixture::new();
        let studio = f.add(Category::Fitness, "studio 54 dance");
        f.add(Category::Fitness, "dance class");
        assert_eq!(f.find("studio 54"), vec![studio]);
    }

    #[test]
    fn limit_is_respected() {
        let mut f = Fixture::new();
        for _ in 0..5 {
            f.add(Category::Food, "poha");
        }
        for (limit, expected) in [(0, 0), (3, 3), (u32::MAX, 5)] {
            for text in ["poha", "food", "food poha"] {
                let query = SearchQuery {
                    text,
                    category: None,
                };
                assert_eq!(
                    f.0.search(&query, limit).unwrap().len(),
                    expected,
                    "{text} {limit}"
                );
            }
        }
    }

    #[test]
    fn hindi_particles_do_not_match_on_their_own() {
        let mut f = Fixture::new();
        let momos = f.add(Category::Food, "old delhi ke momos, hai na");
        let kerala = f.add(Category::Travel, "Kerala backwaters kayaking");
        let glue = f.add(Category::Other, "kahan se aur kaise, की है");
        assert_eq!(f.find("delhi ke momos"), [momos]);
        assert_eq!(f.find("momos ka video"), [momos]);
        assert_eq!(f.find("kerala mein kahan hai"), [kerala]);
        for text in ["ke", "ka", "kahan hai", "में से को", "है और कहाँ"]
        {
            assert!(f.find(text).is_empty(), "{text}");
        }
        // Two Latin letters are a whole word, not the start of one.
        let ai = f.add(Category::Tech, "AI tools");
        f.add(Category::Food, "aita kitchen");
        assert_eq!(f.find("ai"), [ai]);
        assert!(!f.find("kahan").contains(&glue));
    }

    #[test]
    fn a_plural_is_not_cut_down_to_a_different_word() {
        let mut f = Fixture::new();
        f.add(Category::Shopping, "thrift shop haul, short show");
        assert!(f.find("shoes").is_empty());
        let shoe = f.add(Category::Shopping, "leather shoe");
        let potato = f.add(Category::Food, "potato wedges");
        assert_eq!(f.find("shoes"), [shoe]);
        assert_eq!(f.find("potatoes"), [potato]);
    }

    #[test]
    fn typos_are_corrected_only_when_nothing_matches() {
        let mut f = Fixture::new();
        let kyoto = f.add(Category::Travel, "temples of Kyoto");
        let keto = f.add(Category::Food, "keto snacks");
        let mountains = f.add(Category::Travel, "mountaineering diary");
        assert_eq!(f.find("kyto"), [kyoto]);
        assert_eq!(f.find("kyoot"), [kyoto]);
        assert_eq!(f.find("moutaineerign"), [mountains]);
        assert_eq!(f.find("food kyto"), [kyoto]);
        assert_eq!(f.find("keto"), [keto]);
        assert_eq!(f.find("kyoto ketp"), [kyoto], "a real match stands");
        for text in ["zzzzzz", "kxy", "kioti", "1234"] {
            assert!(f.find(text).is_empty(), "{text}");
        }
        // Deleted words leave the vocabulary.
        f.0.delete_reel(mountains).unwrap();
        assert!(f.find("moutaineerign").is_empty());
    }

    #[test]
    fn distances() {
        let d = |a: &str, b: &str| {
            let a: Vec<char> = a.chars().collect();
            let b: Vec<char> = b.chars().collect();
            distance(&a, &b, 2)
        };
        assert_eq!(d("kyoto", "kyoto"), Some(0));
        assert_eq!(d("kyto", "kyoto"), Some(1));
        assert_eq!(d("kyoot", "kyoto"), Some(1));
        assert_eq!(d("abc", "xyz"), None);
        assert_eq!(d("", "abc"), None);
    }
}
