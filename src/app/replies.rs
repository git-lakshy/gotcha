//! The text of every reply. Instagram cuts messages at 1000 bytes, so each one
//! is built to fit.

use crate::{
    db::Stats,
    types::{Reel, ReelStatus},
};

use super::{
    links,
    text::{ellipsize, one_line, reply_line},
};

pub const MAX_REPLY_BYTES: usize = 990;
/// How many results one reply shows.
pub const MAX_RESULTS: usize = 5;
const MAX_LINK_BYTES: usize = 200;
const SUMMARY_BYTES: usize = 100;
const MORE: &str = "More not shown; add words to narrow it down.";

pub const HELP: &str = "Share a reel with me and I file it. Then type what you remember, like chowmein or goa beach.\n\
recent: latest saves\n\
food, travel, shopping, fitness, tech, learning, entertainment, other\n\
places [city]\n\
info <id>, send <id>\n\
recat <id> <category>\n\
delete <id>\n\
stats\n\
web: see it all on a page";

pub const NO_WEB: &str =
    "The web page is not set up: the server needs PUBLIC_BASE_URL. Try recent instead.";

pub fn web_link(base: &str, token: &str) -> String {
    format!(
        "Your library. The link works for 24 hours and opens it for anyone, so don't forward it.\n{base}/app#k={token}"
    )
}

pub const UNSUPPORTED: &str =
    "I can't read that kind of message. Share a reel, paste an Instagram link, or type help.";

pub const LINK_TIP: &str = "Tip: I can't open Instagram links, so send a few words with one (what, where) to find it later.";

pub const NOTHING_TO_SAVE: &str = "Instagram sent no video or caption for that one, so nothing was saved. \
Try pasting its link with a few words about it.";

fn link_of(reel: &Reel) -> Option<String> {
    reel.source_url
        .as_deref()
        .and_then(links::lasting)
        .filter(|l| l.len() <= MAX_LINK_BYTES)
}

/// The summary, or whatever text there is while there is no summary.
pub fn describe(reel: &Reel, max_bytes: usize) -> String {
    // Every word here came from a stranger, or from a model reading one.
    let summary = reply_line(&reel.summary, max_bytes);
    if !summary.is_empty() {
        return summary;
    }
    let state = match reel.status {
        ReelStatus::Pending => "(processing)",
        ReelStatus::Failed => "(not processed)",
        ReelStatus::Ready => "(no description)",
    };
    let text = [&reel.note, &reel.caption]
        .into_iter()
        .find(|t| !t.trim().is_empty());
    match text {
        Some(t) => one_line(&format!("{state} {}", reply_line(t, max_bytes)), max_bytes),
        None => state.to_string(),
    }
}

/// "#id category - summary", with the link on a second line if there is one.
pub fn entry(reel: &Reel) -> String {
    let mut out = format!(
        "#{} {} - {}",
        reel.id,
        reel.category.as_str(),
        describe(reel, SUMMARY_BYTES)
    );
    if let Some(link) = link_of(reel) {
        out.push('\n');
        out.push_str(&link);
    }
    out
}

/// A header followed by as many whole entries as fit.
pub fn list(header: &str, reels: &[Reel]) -> String {
    let mut out = header.to_string();
    let mut shown = 0;
    for reel in reels.iter().take(MAX_RESULTS) {
        let entry = entry(reel);
        if out.len() + entry.len() + MORE.len() + 2 > MAX_REPLY_BYTES {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&entry);
        shown += 1;
    }
    if shown < reels.len() {
        out.push('\n');
        out.push_str(MORE);
    }
    ellipsize(&out, MAX_REPLY_BYTES)
}

fn age(created_at: i64, now: i64) -> String {
    match now.saturating_sub(created_at) / 86_400 {
        ..=0 => "today".to_string(),
        1 => "yesterday".to_string(),
        days => format!("{days} days ago"),
    }
}

pub fn info(reel: &Reel, now: i64) -> String {
    let mut lines = vec![format!("#{} {}", reel.id, reel.category.as_str())];
    lines.push(describe(reel, 300));
    if !reel.tags.is_empty() {
        lines.push(format!("Tags: {}", reply_line(&reel.tags.join(", "), 150)));
    }
    if !reel.places.is_empty() {
        let places: Vec<String> = reel
            .places
            .iter()
            .map(|p| match &p.city {
                Some(city) => format!("{} ({city})", p.name),
                None => p.name.clone(),
            })
            .collect();
        lines.push(format!("Places: {}", reply_line(&places.join("; "), 200)));
    }
    if !reel.note.trim().is_empty() && !reel.summary.trim().is_empty() {
        lines.push(format!("Your note: {}", reply_line(&reel.note, 100)));
    }
    if let Some(link) = link_of(reel) {
        lines.push(link);
    }
    lines.push(format!("Saved {}.", age(reel.created_at, now)));
    ellipsize(&lines.join("\n"), MAX_REPLY_BYTES)
}

pub fn stats(stats: &Stats) -> String {
    let mut out = format!("{} saved, {} places.", stats.total, stats.places);
    if stats.pending > 0 {
        out.push_str(&format!("\n{} processing.", stats.pending));
    }
    if stats.failed > 0 {
        out.push_str(&format!("\n{} could not be processed.", stats.failed));
    }
    for (category, count) in stats.by_category.iter().filter(|(_, n)| *n > 0) {
        out.push_str(&format!("\n{}: {count}", category.as_str()));
    }
    ellipsize(&out, MAX_REPLY_BYTES)
}

/// One line per place, newest reel first.
pub fn places(reels: &[Reel]) -> String {
    let mut out = String::from("Places you saved:");
    for reel in reels {
        for place in &reel.places {
            let name = match &place.city {
                Some(city) => format!("{}, {city}", place.name),
                None => place.name.clone(),
            };
            let line = format!("\n#{} {}", reel.id, reply_line(&name, 100));
            if out.len() + line.len() + MORE.len() + 2 > MAX_REPLY_BYTES {
                out.push('\n');
                out.push_str("More not shown; try places <city>.");
                return out;
            }
            out.push_str(&line);
        }
    }
    if reels.iter().all(|r| r.places.is_empty()) {
        return "No places saved yet.".to_string();
    }
    out
}

/// Sent when a reel has been processed.
pub fn processed(reel: &Reel, caption_only: bool) -> String {
    let mut out = format!("Filed {}", entry(reel));
    if caption_only {
        out.push_str("\n(I couldn't read the video, so this is from the text only.)");
    }
    ellipsize(&out, MAX_REPLY_BYTES)
}

pub fn gave_up(id: i64) -> String {
    format!("I couldn't process #{id}. It is still saved; try info {id}.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Category, Place};

    fn reel(id: i64, summary: &str, url: Option<&str>) -> Reel {
        Reel {
            id,
            sender_id: "1".into(),
            message_id: "m".into(),
            reel_video_id: None,
            source_url: url.map(str::to_string),
            caption: String::new(),
            note: String::new(),
            transcript: String::new(),
            summary: summary.into(),
            category: Category::Food,
            category_locked: false,
            tags: vec!["chowmein".into()],
            keywords: vec![],
            places: vec![Place {
                id: 1,
                reel_id: id,
                name: "चांदनी चौक 🍜".repeat(20),
                city: Some("Delhi".into()),
                country: None,
                lat: None,
                lon: None,
            }],
            thumbnail_path: None,
            video_path: None,
            status: ReelStatus::Ready,
            created_at: 0,
        }
    }

    #[test]
    fn every_reply_fits_one_message() {
        let long_link = format!("https://www.instagram.com/reel/{}/", "a".repeat(64));
        let reels: Vec<Reel> = (1..40)
            .map(|i| reel(i, &"चाउमीन 🍜 noodles\n".repeat(50), Some(&long_link)))
            .collect();
        for text in [
            list("Results:", &reels),
            info(&reels[0], 1_000_000),
            places(&reels),
            processed(&reels[0], true),
            HELP.to_string(),
        ] {
            assert!(text.len() <= MAX_REPLY_BYTES, "{} {text}", text.len());
        }
        let listed = list("Results:", &reels);
        assert!(
            listed.matches("\n#").count() >= 3,
            "a few results fit: {listed}"
        );
        assert!(listed.ends_with(MORE));
    }

    #[test]
    fn entries_link_only_to_lasting_pages() {
        let web = entry(&reel(
            3,
            "Best chowmein",
            Some("https://www.instagram.com/reel/a/"),
        ));
        assert_eq!(
            web,
            "#3 food - Best chowmein\nhttps://www.instagram.com/reel/a/"
        );
        let cdn = entry(&reel(
            3,
            "Best chowmein",
            Some("https://lookaside.fbsbx.com/x?s=1"),
        ));
        assert_eq!(cdn, "#3 food - Best chowmein");
    }

    #[test]
    fn unprocessed_reels_show_their_text() {
        let mut r = reel(1, "", None);
        r.status = ReelStatus::Pending;
        r.caption = "Momos\nat Majnu ka Tila".into();
        assert_eq!(describe(&r, 100), "(processing) Momos at Majnu ka Tila");
    }
}
