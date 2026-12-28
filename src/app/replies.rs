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
    "There is no list to go on with. Type find and what you remember, like find momos in delhi.";

pub const HELP: &str = "Share a reel with me and I file it.\n\
find momos in delhi: search by what you remember\n\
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

const ACCOUNT: &str = "@gotcha.on";

/// What anything that is no command is answered with.
pub fn hello(newest: Option<&Reel>, follows: bool) -> String {
    let first = if follows {
        String::new()
    } else {
        format!("First, follow {ACCOUNT}.\n\n")
    };
    match newest {
        Some(reel) => format!(
            "Hi. {first}Share a new reel to save it, or type find and what you remember about one, like:\nfind {}",
            example(reel)
        ),
        None => format!(
            "Hi, I'm gotcha. {first}Share a reel with me: I watch it, note what and where it is, and \
             keep it for you alone. To get it back, type find and what you remember, like:\nfind {EXAMPLE}"
        ),
    }
}

const EXAMPLE: &str = "momos in delhi";

/// Two words that find this reel: the longest ones of its title.
fn example(reel: &Reel) -> String {
    let title = title(reel).to_lowercase();
    let words: Vec<&str> = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 3 && w.chars().all(char::is_alphabetic))
        .collect();
    let mut longest: Vec<usize> = (0..words.len()).collect();
    longest.sort_by_key(|i| std::cmp::Reverse(words.get(*i).map_or(0, |w| w.len())));
    longest.truncate(2);
    longest.sort_unstable();
    let picked: Vec<&str> = longest
        .iter()
        .filter_map(|i| words.get(*i).copied())
        .collect();
    if picked.is_empty() {
        EXAMPLE.to_string()
    } else {
        picked.join(" ")
    }
}

/// Said to people who are not in yet.
pub fn waitlist(url: &str, follows: bool) -> String {
    let list = "the waitlist with your Instagram username or email";
    let steps = if follows {
        format!("To start, join {list}:")
    } else {
        format!("To start:\n1. Follow {ACCOUNT}\n2. Join {list}:")
    };
    format!(
        "Hi, I'm gotcha. Send me a reel and I keep it, then find it again when you ask.\n\n{steps}\n{url}"
    )
}

pub const FULL: &str = "gotcha is full for now, so I can't keep this.";

pub const NO_WEB: &str =
    "The web page is not set up: the server needs PUBLIC_BASE_URL. Try recent instead.";

pub fn web_link(base: &str, token: &str) -> String {
    format!(
        "Your library. The link works for 24 hours and opens it for anyone, so don't forward it.\n{base}/app#k={token}"
    )
}

pub const UNSUPPORTED: &str =
    "Unable to save that. Share a reel with me, or paste its Instagram link.";

pub fn daily_limit(limit: u32) -> String {
    format!(
        "Unable to save that one: {limit} reels a day is the most I can take. Send it again tomorrow."
    )
}

pub fn forget_check(total: u64) -> String {
    format!("This deletes all {total} reels you saved, for good. To go ahead, type forget me yes.")
}

pub const NOTHING_TO_SAVE: &str =
    "Unable to save that one: Instagram sent me nothing of it. Try pasting its link.";

pub fn link_of(reel: &Reel) -> Option<String> {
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
    let out = format!("{}\n{}{}", title(reel), details(reel, now), about(reel));
    ellipsize(&out, MAX_REPLY_BYTES)
}

/// What is in a reel, below its name: summary, places and the person's own note.
fn about(reel: &Reel) -> String {
    let mut out = String::new();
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
    out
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

/// What became of a reel: the one message about saving it. The `first` one of a
/// person comes with how to find it.
pub fn processed(reel: &Reel, caption_only: bool, first: bool) -> String {
    if reel.category == Category::Missed {
        return format!(
            "Saved, but I couldn't tell what #{0} is about. To file it, type recat {0} and a category, like food.",
            reel.id
        );
    }
    let mut out = format!(
        "Saved: {}\nFiled in {}, #{}{}",
        title(reel),
        reel.category.label(),
        reel.id,
        about(reel)
    );
    if caption_only {
        out.push_str("\n\nI couldn't watch the video, so this is from its words only.");
    }
    if first {
        out.push_str(&format!(
            "\n\nTo get it back, type find and what you remember, like find {}.",
            example(reel)
        ));
    }
    ellipsize(&out, MAX_REPLY_BYTES)
}

pub fn put_off(id: i64) -> String {
    format!(
        "Saved #{id}. I've watched all the videos I can for today, so I'll file it within a day."
    )
}

/// For a link that stays unopened (`OPEN_LINKS`) and came without words.
pub fn link_only(id: i64) -> String {
    format!(
        "Saved #{id}, but only its link: I can't open it. Send it again with a few words (what, where) to find it later."
    )
}

pub fn gave_up(reel: &Reel) -> String {
    let which = match link_of(reel) {
        Some(link) => format!("Unable to save this reel:\n{link}\n\n"),
        None => "Unable to save the reel you sent. ".to_string(),
    };
    format!(
        "{which}It may be private or deleted. Paste its link with a few words about it and I keep those."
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
            processed(&reels[0], true, true),
            gave_up(&reels[0]),
            hello(Some(&reels[0]), false),
            hello(None, false),
            waitlist(&long_link, false),
            HELP.to_string(),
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
        assert_eq!(
            info(&named, 86_400),
            "Hakka noodles\nfood, saved yesterday, #3\n\nA person cooks noodles."
        );
    }

    #[test]
    fn one_message_says_all_about_a_saved_reel() {
        let mut saved = reel(8, "A cook fills a tin with cookies.", None);
        saved.title = "Cookie tin".into();
        saved.note = "for mum".into();
        saved.places[0].name = "Blinkit".into();
        assert_eq!(
            processed(&saved, false, false),
            "Saved: Cookie tin\nFiled in food, #8\n\nA cook fills a tin with cookies.\n\n\
             Places: Blinkit\n\nYour note: for mum"
        );
        assert!(processed(&saved, false, true).contains("\n\nTo get it back, type find"));
    }

    #[test]
    fn the_example_is_two_words_of_the_title() {
        for (title, words) in [
            ("Cinnamon Kitchen Cookie Tin", "cinnamon kitchen"),
            ("36 Button Animation Ideas", "button animation"),
            ("Goa", EXAMPLE),
            ("चाउमीन की दुकान", "चाउमीन दुकान"),
        ] {
            let mut named = reel(3, "", None);
            named.title = title.into();
            assert_eq!(example(&named), words);
        }
    }

    #[test]
    fn a_failure_names_the_reel_if_it_can() {
        let link = "https://www.instagram.com/reel/a/";
        assert!(gave_up(&reel(3, "", Some(link))).contains(&format!("\n{link}\n")));
        let shared = reel(3, "", Some("https://lookaside.fbsbx.com/x?s=1"));
        assert!(!gave_up(&shared).contains("http"));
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
