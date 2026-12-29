use super::defang;
use crate::types::truncate;

/// One line of at most `max_bytes`: control characters and runs of space become
/// one space, and a cut is marked with "...".
pub fn one_line(s: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    for word in s.split(|c: char| c.is_whitespace() || c.is_control()) {
        if word.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if out.len() > max_bytes {
            break;
        }
    }
    ellipsize(&out, max_bytes)
}

/// `one_line` for text that goes into a reply: nothing in it may become a link.
pub fn reply_line(s: &str, max_bytes: usize) -> String {
    one_line(&defang(&one_line(s, s.len())), max_bytes)
}

pub fn ellipsize(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let cut = truncate(s, max_bytes.saturating_sub(3)).trim_end();
    let mut out = format!("{cut}...");
    out.truncate(truncate(&out, max_bytes).len());
    out
}

/// The first words that fit, without a mark where it was cut.
pub fn whole_words(s: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    for word in s.split(' ') {
        if out.len() + word.len() + 1 > max_bytes && !out.is_empty() {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    let end = |c: char| matches!(c, ',' | '.' | ':' | ';' | '-');
    truncate(&out, max_bytes).trim_end_matches(end).to_string()
}

/// Replaces URL queries, fragments and token parameters, which carry credentials.
pub fn redact_queries(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for piece in s.split_inclusive(char::is_whitespace) {
        let body = piece.trim_end_matches(char::is_whitespace);
        let tail = piece.get(body.len()..).unwrap_or_default();
        let url_start = body.find("://");
        let cut = url_start
            .and_then(|start| body.get(start..)?.find(['?', '#']).map(|i| start + i + 1))
            .or_else(|| {
                body.find("access_token=")
                    .map(|i| i + "access_token=".len())
            });
        match cut.and_then(|i| body.get(..i)) {
            Some(kept) => {
                out.push_str(kept);
                out.push_str("<redacted>");
            }
            None => out.push_str(body),
        }
        out.push_str(tail);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_on_character_boundaries() {
        for max in 0..40 {
            assert!(one_line("चाउमीन 🍜🍜 noodles", max).len() <= max);
        }
        assert_eq!(one_line("  a\n\tb\u{0} c ", 100), "a b c");
        assert_eq!(one_line("abcdefghij", 6), "abc...");
    }

    #[test]
    fn hides_queries_and_tokens() {
        let msg = "error for url (https://graph.instagram.com/me?access_token=SECRET) x access_token=ALSO y";
        let safe = redact_queries(msg);
        assert!(!safe.contains("SECRET") && !safe.contains("ALSO"), "{safe}");
        assert!(safe.ends_with(" y"));
        assert_eq!(redact_queries("what? nothing"), "what? nothing");
    }
}
