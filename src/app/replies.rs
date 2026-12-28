//! The text of every reply. Instagram cuts messages at 1000 bytes, so each one
//! is built to fit.

use crate::{
    db::Stats,
    instagram::Card,
    types::{Category, Reel, ReelStatus},
};

use super::{
    links,
    text::{ellipsize, one_line, reply_line, whole_words},
};

pub const MAX_REPLY_BYTES: usize = 990;
/// Reels in one list. The rest come with "more".
pub const PAGE: usize = 5;
const MAX_LINK_BYTES: usize = 200;
const TITLE_BYTES: usize = 60;
const MORE: &str = "Send more for the next ones.";

pub const NO_MORE: &str = "That was all of them.";
pub const NOTHING_BEFORE: &str =
    "There is no list to go on with. Type what you remember, like momos.";

pub const HELP: &str = "Share a reel with me and I file it. To find it, type what you remember, like chowmein or goa beach.\n\
recent: latest saves\n\
food, travel, shopping, fitness, tech, learning, entertainment, other\n\
missed: the ones I could not place\n\
places [city]\n\
more: the next ones of the last list\n\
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

/// What a reel is, in a few words.
pub fn title(reel: &Reel) -> String {
    let title = reply_line(&reel.title, TITLE_BYTES);
    if !title.is_empty() {
        return title;
    }
    let words = [&reel.summary, &reel.note, &reel.caption]
        .into_iter()
        .map(|text| whole_words(&reply_line(text, 2 * TITLE_BYTES), TITLE_BYTES))
        .find(|words| !words.is_empty());
    words.unwrap_or_else(|| {
        match reel.status {
            ReelStatus::Pending => "One I'm still watching",
            _ => "One I couldn't open",
        }
        .to_string()
    })
}

/// Where it was filed and when: the quieter line under a title.
fn details(reel: &Reel, now: i64) -> String {
    let mut parts = vec![reel.category.label().to_string()];
    if let Some(place) = reel.places.first() {
        parts.push(reply_line(&place.name, 60));
    }
    parts.push(format!("saved {}", age(reel.created_at, now)));
    parts.push(format!("#{}", reel.id));
    parts.join(", ")
}

/// One reel with its link, for the command line.
pub fn entry(reel: &Reel, now: i64) -> String {
    let mut out = format!("{}\n{}", title(reel), details(reel, now));
    if let Some(link) = link_of(reel) {
        out.push('\n');
        out.push_str(&link);
    }
    out
}

/// The reel as a card, if it has a lasting link for its button.
pub fn card(reel: &Reel, now: i64) -> Option<Card> {
    Some(Card {
        title: title(reel),
        subtitle: ellipsize(&details(reel, now), 80),
        link: link_of(reel)?,
        picture: None,
    })
}

/// One page of titles, after `before` others. Cards follow it, but not on a
/// computer, so it has to be enough by itself.
pub fn list(header: &str, before: usize, reels: &[Reel], more: bool) -> String {
    let mut out = format!("{header}\n");
    for (number, reel) in (before + 1..).zip(reels) {
        out.push_str(&format!("\n{number}. {}", title(reel)));
    }
    if more {
        out.push_str("\n\n");
        out.push_str(MORE);
    }
    ellipsize(&out, MAX_REPLY_BYTES)
}

/// "12 saved in food, newest today", then "6 to 10 of 12 saved in food".
pub fn count_line(total: u64, place: &str, before: usize, reels: &[Reel], now: i64) -> String {
    if before > 0 {
        let (first, last) = (before + 1, before + reels.len());
        return format!("{first} to {last} of {total} saved{place}");
    }
    let newest = reels.first().map_or(now, |r| r.created_at);
    format!("{total} saved{place}, newest {}", age(newest, now))
}

/// "3 found for goa beach", or "The 5 closest to goa beach" when there are `more`.
pub fn found_line(query: &str, before: usize, shown: usize, more: bool) -> String {
    let query = reply_line(query, 60);
    match (before, more) {
        (0, false) => format!("{shown} found for {query}"),
        (0, true) => format!("The {shown} closest to {query}"),
        _ => format!("More for {query}"),
    }
}

fn age(created_at: i64, now: i64) -> String {
    match now.saturating_sub(created_at) / 86_400 {
        ..=0 => "today".to_string(),
        1 => "yesterday".to_string(),
        days => format!("{days} days ago"),
    }
}

/// Everything worth knowing about one reel, without its link.
pub fn info(reel: &Reel, now: i64) -> String {
    let mut out = format!("{}\n{}", title(reel), details(reel, now));
    let summary = reply_line(&reel.summary, 300);
    // Without a title of its own, a short summary has just been said.
    if !summary.is_empty() && summary != title(reel) {
        out.push_str(&format!("\n\n{summary}"));
    }
    if !reel.places.is_empty() {
        let names: Vec<&str> = reel.places.iter().map(|p| p.name.as_str()).collect();
        out.push_str(&format!(
            "\n\nPlaces: {}",
            reply_line(&names.join(", "), 250)
        ));
    }
    if !reel.note.trim().is_empty() {
        out.push_str(&format!("\n\nYour note: {}", reply_line(&reel.note, 100)));
    }
    ellipsize(&out, MAX_REPLY_BYTES)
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
    let mut out = String::from("Places you saved\n");
    for reel in reels {
        for place in &reel.places {
            let name = match &place.city {
                Some(city) => format!("{}, {city}", place.name),
                None => place.name.clone(),
            };
            let line = format!("\n{} (#{})", reply_line(&name, 100), reel.id);
            if out.len() + line.len() + 40 > MAX_REPLY_BYTES {
                out.push_str("\n\nThere are more. Try places and a city.");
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
    let mut out = format!(
        "{}\nFiled in {}, #{}",
        title(reel),
        reel.category.label(),
        reel.id
    );
    if caption_only {
        out.push_str("\n\nI couldn't watch the video, so this is from its words only.");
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
            title: String::new(),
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
            list("Results:", 5, &reels[..PAGE], true),
            info(&reels[0], 1_000_000),
            places(&reels),
            processed(&reels[0], true),
            HELP.to_string(),
            WELCOME.to_string(),
        ] {
            assert!(text.len() <= MAX_REPLY_BYTES, "{} {text}", text.len());
        }
        let listed = list("39 found", 5, &reels[..PAGE], true);
        assert!(listed.contains("\n6. ") && listed.contains("\n10. "));
        assert!(!listed.contains("http"), "{listed}");
        assert!(listed.ends_with(MORE), "{listed}");
    }

    #[test]
    fn a_list_is_titles_and_nothing_else() {
        let mut named = reel(3, "A person cooks noodles.", None);
        named.title = "Hakka noodles".into();
        let long = "A showcase of 36 different animation styles for the buttons of an app";
        let reels = [named.clone(), reel(4, long, None)];
        assert_eq!(
            list("2 saved in food, newest today", 0, &reels, false),
            "2 saved in food, newest today\n\n1. Hakka noodles\n\
             2. A showcase of 36 different animation styles for the buttons"
        );
        named.places.clear();
        assert_eq!(processed(&named, false), "Hakka noodles\nFiled in food, #3");
        assert_eq!(
            info(&named, 86_400),
            "Hakka noodles\nfood, saved yesterday, #3\n\nA person cooks noodles."
        );
    }

    #[test]
    fn entries_link_only_to_lasting_pages() {
        let mut cooked = reel(
            3,
            "Best chowmein",
            Some("https://www.instagram.com/reel/a/"),
        );
        cooked.places.clear();
        assert_eq!(
            entry(&cooked, 0),
            "Best chowmein\nfood, saved today, #3\nhttps://www.instagram.com/reel/a/"
        );
        cooked.source_url = Some("https://lookaside.fbsbx.com/x?s=1".into());
        assert_eq!(entry(&cooked, 0), "Best chowmein\nfood, saved today, #3");
    }

    #[test]
    fn unprocessed_reels_show_their_text() {
        let mut r = reel(1, "", None);
        r.status = ReelStatus::Pending;
        r.caption = "Momos\nat Majnu ka Tila".into();
        assert_eq!(describe(&r, 100), "(processing) Momos at Majnu ka Tila");
    }
}
