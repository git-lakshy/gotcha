//! The text of every reply. Instagram cuts messages at 1000 bytes, so each one
//! is built to fit.

use crate::{
    db::Stats,
    types::{Category, Reel, ReelStatus},
};

use super::{
    links,
    text::{ellipsize, one_line, reply_line},
};

pub const MAX_REPLY_BYTES: usize = 990;
pub const MAX_RESULTS: usize = 5;
const MAX_LINK_BYTES: usize = 200;
const SUMMARY_BYTES: usize = 100;
const MORE: &str = "More not shown; add words to narrow it down.";

pub const HELP: &str = "Share a reel with me and I file it. To find it, type what you remember, like chowmein or goa beach.\n\
recent: latest saves\n\
food, travel, shopping, fitness, tech, learning, entertainment, other\n\
missed: the ones I could not place\n\
places [city]\n\
info <id>, send <id>\n\
recat <id> <category>\n\
delete <id>\n\
stats\n\
web: see it all on a page\n\
forget me: delete everything you saved";

pub const WELCOME: &str = "I'm gotcha. Share a reel with me: I watch it, note what and where it is, and \
keep it for you alone. Later, type what you remember, like momos or that waterfall, and I find it.\n\
There is nothing to sign up for. Your first reel gets you in.";

/// Added to the reply to somebody's first reel.
pub const JOINED: &str =
    "You're in. Once it's filed, type anything you remember about it and I find it again.";

pub const HELLO: &str = "Hi. Type what you remember about a reel, or share a new one.";

pub const FULL: &str = "gotcha is full for now, so I can't keep this. Leave your email at \
https://gotcha.moyst.dev/join and I'll write when there is room.";

pub const NO_WEB: &str =
    "The web page is not set up: the server needs PUBLIC_BASE_URL. Try recent instead.";

pub fn web_link(base: &str, token: &str) -> String {
    format!(
        "Your library. The link works for 24 hours and opens it for anyone, so don't forward it.\n{base}/app#k={token}"
    )
}

pub const UNSUPPORTED: &str =
    "I can't read that kind of message. Share a reel, paste an Instagram link, or type help.";

/// Only said when links are not opened (`OPEN_LINKS`).
pub const LINK_TIP: &str = "Tip: I can't open Instagram links, so send a few words with one (what, where) to find it later.";

pub fn daily_limit(limit: u32) -> String {
    format!("Not saved: that is more than {limit} reels today. Send it again tomorrow.")
}

pub fn forget_check(total: u64) -> String {
    format!("This deletes all {total} reels you saved, for good. To go ahead, type forget me yes.")
}

pub const NOTHING_TO_SAVE: &str = "Instagram sent no video or caption for that one, so nothing was saved. \
Try pasting its link with a few words about it.";

fn link_of(reel: &Reel) -> Option<String> {
    reel.source_url
        .as_deref()
        .and_then(links::lasting)
        .filter(|l| l.len() <= MAX_LINK_BYTES)
}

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

pub fn entry(reel: &Reel) -> String {
    let mut out = format!(
        "#{} {} - {}",
        reel.id,
        reel.category.label(),
        describe(reel, SUMMARY_BYTES)
    );
    if let Some(link) = link_of(reel) {
        out.push('\n');
        out.push_str(&link);
    }
    out
}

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
    let mut lines = vec![format!("#{} {}", reel.id, reel.category.label())];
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
        out.push_str(&format!("\n{}: {count}", category.label()));
    }
    ellipsize(&out, MAX_REPLY_BYTES)
}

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

pub fn processed(reel: &Reel, caption_only: bool) -> String {
    if reel.category == Category::Missed {
        return format!(
            "Missed this one: I couldn't tell what #{0} is about. To file it, type recat {0} and a category, like food.",
            reel.id
        );
    }
    let mut out = format!("Filed {}", entry(reel));
    if caption_only {
        out.push_str("\n(I couldn't read the video, so this is from the text only.)");
    }
    ellipsize(&out, MAX_REPLY_BYTES)
}

pub fn put_off(id: i64) -> String {
    format!(
        "Saved #{id}. I've watched all the videos I can for today, so I'll file it within a day."
    )
}

pub fn gave_up(id: i64) -> String {
    format!(
        "Missed this one: I couldn't open #{id}, and no words came with it. Send it again with a few words about it."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Place;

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
            WELCOME.to_string(),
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
