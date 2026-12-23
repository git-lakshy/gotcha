//! Text normalisation shared by indexing, place matching and search.

use crate::app::text::one_line;

/// Removes characters that are invisible inside words and settles the two encodings
/// of Devanagari nukta letters, so indexed text and queries agree.
pub(crate) fn searchable(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            // Soft hyphen, joiners and variation selectors. The selectors count as
            // marks, so would otherwise become tokens of their own after an emoji.
            '\u{00AD}' | '\u{200B}'..='\u{200D}' | '\u{2060}' | '\u{FEFF}' | '\u{20E3}' => {}
            '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}' => {}
            '\u{0958}'..='\u{095F}' => {
                let base = match c {
                    '\u{0958}' => '\u{0915}',
                    '\u{0959}' => '\u{0916}',
                    '\u{095A}' => '\u{0917}',
                    '\u{095B}' => '\u{091C}',
                    '\u{095C}' => '\u{0921}',
                    '\u{095D}' => '\u{0922}',
                    '\u{095E}' => '\u{092B}',
                    _ => '\u{092F}',
                };
                out.push(base);
                out.push('\u{093C}');
            }
            _ => out.push(c),
        }
    }
    out
}

/// Case-insensitive comparison key with runs of white space collapsed.
pub(crate) fn fold(s: &str) -> String {
    searchable(s)
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// What the geocoder is asked for a place; `None` if it has no usable name.
pub(crate) fn place_query(name: &str, city: Option<&str>, country: Option<&str>) -> Option<String> {
    let name = one_line(name, 200);
    if name.is_empty() {
        return None;
    }
    let rest = [city, country].into_iter().flatten();
    let parts: Vec<String> = std::iter::once(name)
        .chain(rest.map(|p| one_line(p, 100)))
        .filter(|p| !p.is_empty())
        .collect();
    Some(parts.join(", "))
}
