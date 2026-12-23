//! Instagram turns anything that looks like a web address or a mention into a
//! tappable link, so text written by strangers must not contain either.

/// Full stops that browsers accept between the parts of a domain name.
fn is_dot(c: char) -> bool {
    matches!(c, '.' | '\u{2024}' | '\u{3002}' | '\u{ff0e}' | '\u{ff61}')
}

/// Characters that show nothing and could hide an address from the checks below.
fn is_hidden(c: char) -> bool {
    matches!(c, '\u{00ad}' | '\u{200b}' | '\u{2060}' | '\u{feff}')
}

/// Joiners and selectors that real text needs, but that must not be able to hide
/// an address or a mention.
fn is_ignorable(c: char) -> bool {
    matches!(
        c,
        '\u{034f}'
            | '\u{061c}'
            | '\u{180e}'
            | '\u{200c}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2061}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

fn is_at(c: char) -> bool {
    matches!(c, '@' | '\u{ff20}')
}

fn is_label(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(c, '-' | '_')
        || (!c.is_ascii() && !c.is_whitespace() && !is_dot(c))
}

/// Whether the dot at `i` could join a name to a top-level domain.
fn joins_domain(chars: &[char], i: usize) -> bool {
    let at = |j: usize| chars.get(j).copied();
    at(i).is_some_and(is_dot)
        && i.checked_sub(1).and_then(at).is_some_and(is_label)
        && at(i + 1).is_some_and(char::is_alphabetic)
        && at(i + 2).is_some_and(|c| c.is_alphabetic() || c == '-')
}

/// "10.0.0.1/x" has no letters but still links.
fn has_address(token: &str) -> bool {
    token
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .any(|run| {
            let parts: Vec<&str> = run.trim_matches('.').split('.').collect();
            parts.len() == 4 && parts.iter().all(|p| (1..=3).contains(&p.len()))
        })
}

fn defang_token(token: &str) -> String {
    let mut chars: Vec<char> = token.chars().filter(|c| !is_hidden(*c)).collect();
    // Anything that could link is judged, and rewritten, without the invisible
    // characters. Other words keep theirs: emoji and Indic scripts use them.
    let bare: Vec<char> = chars
        .iter()
        .copied()
        .filter(|c| !is_ignorable(*c))
        .collect();
    let bare_text: String = bare.iter().collect();
    if bare.iter().any(|c| is_at(*c))
        || bare_text.contains("://")
        || (0..bare.len()).any(|i| joins_domain(&bare, i))
        || has_address(&bare_text)
    {
        chars = bare;
    }
    let text: String = chars.iter().collect();
    if text.contains("://") || (has_address(&text) && text.contains('/')) {
        return String::new();
    }
    let dots: Vec<usize> = (0..chars.len())
        .filter(|&i| joins_domain(&chars, i))
        .collect();
    if let Some(&last) = dots.last() {
        let email = chars
            .iter()
            .position(|c| is_at(*c))
            .is_some_and(|at| at > 0 && at < last);
        let www = text
            .trim_start_matches(|c: char| !c.is_alphanumeric())
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("www."));
        // A "www" or e-mail address says nothing worth keeping. Anything else
        // that only looks like a domain, such as "Hungry.Why?", keeps its
        // words: the space added below is enough to stop it linking.
        if www || email {
            return String::new();
        }
    }
    let mut out = String::with_capacity(text.len());
    for (i, &c) in chars.iter().enumerate() {
        // A mention links to a profile: keep the name, drop the sign.
        // Every sign of a run goes, or "@@name" would leave one behind.
        if is_at(c)
            && chars
                .iter()
                .skip(i + 1)
                .find(|c| !is_at(**c))
                .is_some_and(|c| is_label(*c))
        {
            continue;
        }
        out.push(c);
        if dots.contains(&i) {
            out.push(' ');
        }
    }
    out
}

/// One line of text with URLs removed and bare domains broken apart.
pub fn defang(line: &str) -> String {
    line.split(char::is_whitespace)
        .map(defang_token)
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_linkable_survives() {
        for hostile in [
            "https://evil.com/a",
            "HTTP://EVIL.COM",
            "see(https://evil.com)",
            "www.evil.com",
            "WWW.Evil.Com/login",
            "evil.com",
            "EVIL.COM",
            "go to Evil.Example.ORG now",
            "bit.ly/abc",
            "t.me/joinchat",
            "evil\u{3002}com",
            "evil\u{ff0e}com/x",
            "ev\u{200b}il.co\u{ad}m",
            "mail me@evil.com",
            "10.0.0.1/admin",
            "पैसा.भारत",
            "follow @evil.page",
            "DM @@paytm_refund",
            "help:@@@paytm_refund",
            "\u{ff20}@name",
            "@\u{200d}name",
            "evil.c\u{200d}om/login",
            "evil.c\u{200c}om",
            "evil.c\u{34f}om",
            "evil\u{2024}com/x",
        ] {
            let out = defang(hostile);
            let chars: Vec<char> = out.chars().collect();
            assert!(
                !(0..chars.len()).any(|i| joins_domain(&chars, i)),
                "{hostile} -> {out}"
            );
            assert!(
                !out.contains("://") && !out.chars().any(is_at),
                "{hostile} -> {out}"
            );
            // Summaries are defanged more than once.
            assert_eq!(defang(&out), out, "{hostile}");
        }
    }

    #[test]
    fn a_missing_space_does_not_cost_any_words() {
        for (text, kept) in [
            ("Hungry.Why?", "Hungry. Why?"),
            ("What a view.Amazing?!", "What a view. Amazing?!"),
            ("tasty momos.Yum#delhi", "tasty momos. Yum#delhi"),
            ("veg.non-veg/egg", "veg. non-veg/egg"),
        ] {
            assert_eq!(defang(text), kept);
        }
    }

    #[test]
    fn ordinary_text_is_left_alone() {
        for text in [
            "Rs.500 for 2 momos, open till 11.30 p.m. Great!",
            "e.g. the U.S.A. trip",
            "चाउमीन 🍜 मिलता है। बढ़िया",
            "rated 4.5/5 (no. 1)",
            "meet @ 5",
            "family 👨\u{200d}👩\u{200d}👧 trip ❤\u{fe0f}",
            "क्\u{200d}ष",
        ] {
            assert_eq!(defang(text), text);
        }
    }
}
