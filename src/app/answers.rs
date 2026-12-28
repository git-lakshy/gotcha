//! Answers commands and searches, each person from their own library.

use crate::{
    db::{Db, list_key},
    instagram::Card,
    search::SearchQuery,
    types::{Category, Reel, now},
};

use super::{
    App, LIST_PAGE,
    commands::{self, Command},
    files, links,
    outgoing::{Outgoing, text_to},
    replies,
    text::{ellipsize, reply_line},
};

pub(super) fn run(app: &App, sender: &str, command: Command) -> anyhow::Result<Vec<Outgoing>> {
    let db = &app.db.library(sender);
    let no_reel = |id: i64| format!("No reel #{id}.");
    let reply = match command {
        Command::Help => replies::HELP.to_string(),
        Command::Usage(usage) => usage.to_string(),
        Command::Hello => if db.recent(1, 0)?.is_empty() {
            replies::WELCOME
        } else {
            replies::HELLO
        }
        .to_string(),
        Command::Recent | Command::Category(_) | Command::Places(Some(_)) | Command::Search(_) => {
            return list(app, sender, command, Shown::default());
        }
        Command::More => {
            let Some(shown) = Shown::load(app, sender)? else {
                return Ok(vec![text_to(sender, replies::NOTHING_BEFORE)]);
            };
            return list(app, sender, commands::parse(&shown.ask), shown);
        }
        Command::Stats => replies::stats(&db.stats()?),
        Command::Web => app
            .config
            .public_base_url
            .as_deref()
            .zip(app.sessions.as_ref().and_then(|s| s.issue(sender, now())))
            .map_or_else(
                || replies::NO_WEB.to_string(),
                |(base, token)| replies::web_link(base, &token),
            ),
        Command::Places(None) => replies::places(&reels_with_places(db)?),
        Command::Info(id) => match db.get_reel(id)? {
            None => no_reel(id),
            Some(reel) => return Ok(whole(app, sender, &reel)),
        },
        Command::Pick(number) => {
            let Some(shown) = Shown::load(app, sender)? else {
                let search = Command::Search(number.to_string());
                return list(app, sender, search, Shown::default());
            };
            match shown.ids.get(number.saturating_sub(1)) {
                None => format!("The last list has {} reels.", shown.ids.len()),
                Some(id) => match db.get_reel(*id)? {
                    None => "That one is deleted.".to_string(),
                    Some(reel) => return Ok(whole(app, sender, &reel)),
                },
            }
        }
        Command::Forget(false) => replies::forget_check(db.stats()?.total),
        Command::Forget(true) => {
            let deleted = app.db.forget(sender)?;
            files::remove_deleted(&app.config.data_dir, &deleted);
            format!(
                "Deleted {} reels and everything else I kept about you.",
                deleted.count
            )
        }
        Command::Delete(id) => {
            let deleted = db.delete_reel(id)?;
            if deleted.count == 0 {
                no_reel(id)
            } else {
                files::remove_deleted(&app.config.data_dir, &deleted);
                format!("Deleted #{id}.")
            }
        }
        Command::Recat(id, category) => {
            if db.set_category(id, category)? {
                format!("#{id} is now {}.", category.label())
            } else {
                no_reel(id)
            }
        }
        Command::UnknownCategory(name) => {
            let names: Vec<&str> = crate::types::Category::ALL
                .iter()
                .map(|c| c.as_str())
                .collect();
            format!(
                "There is no category {}. Choose: {}.",
                reply_line(&name, 40),
                names.join(", ")
            )
        }
        Command::Send(id) => match db.get_reel(id)? {
            None => no_reel(id),
            Some(reel) => return Ok(vec![send_reel(app, sender, &reel)]),
        },
    };
    Ok(vec![text_to(sender, reply)])
}

fn reels_with_places(db: &Db) -> anyhow::Result<Vec<Reel>> {
    let mut found = Vec::new();
    for page in 0..25 {
        let reels = db.recent(LIST_PAGE, page * LIST_PAGE)?;
        let count = reels.len();
        found.extend(reels.into_iter().filter(|r| !r.places.is_empty()));
        if count < LIST_PAGE as usize || found.len() >= 50 {
            break;
        }
    }
    Ok(found)
}

/// The list a person was sent last: what they asked, and which reels they were
/// shown, so that "more" goes on from there.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Shown {
    ask: String,
    ids: Vec<i64>,
}

impl Shown {
    fn load(app: &App, sender: &str) -> anyhow::Result<Option<Self>> {
        let kept = app.db.kv_get(&list_key(sender))?;
        Ok(kept.and_then(|json| serde_json::from_str(&json).ok()))
    }

    fn save(&self, app: &App, sender: &str) -> anyhow::Result<()> {
        app.db
            .kv_set(&list_key(sender), &serde_json::to_string(self)?)
    }
}

/// The best `limit` reels for a command that asks for some.
fn find(db: &Db, ask: &Command, limit: u32) -> anyhow::Result<Vec<Reel>> {
    match ask {
        Command::Recent => db.recent(limit, 0),
        Command::Category(category) => db.by_category(*category, limit),
        Command::Places(Some(city)) => db.by_place(city, limit),
        Command::Search(text) => {
            let category = None;
            db.search(&SearchQuery { text, category }, limit)
        }
        _ => Ok(Vec::new()),
    }
}

/// The next page of what was asked for, as a list and as cards.
fn list(app: &App, sender: &str, ask: Command, mut shown: Shown) -> anyhow::Result<Vec<Outgoing>> {
    let db = &app.db.library(sender);
    let before = shown.ids.len();
    // One extra tells whether there are more.
    let limit = u32::try_from(before + replies::PAGE + 1).unwrap_or(u32::MAX);
    let mut reels = find(db, &ask, limit)?;
    reels.retain(|reel| !shown.ids.contains(&reel.id));
    if reels.is_empty() {
        return match ask {
            _ if before > 0 => Ok(vec![text_to(sender, replies::NO_MORE)]),
            // "places waterfall" is more likely a search than a town.
            Command::Places(Some(city)) => {
                let search = Command::Search(format!("places {city}"));
                list(app, sender, search, shown)
            }
            ask => Ok(vec![text_to(sender, nothing(db, &ask)?)]),
        };
    }
    let more = reels.len() > replies::PAGE;
    reels.truncate(replies::PAGE);

    let header = header(db, &ask, before, &reels, more)?;
    shown.ask = commands::repeat(&ask).unwrap_or_default();
    shown.ids.extend(reels.iter().map(|reel| reel.id));
    shown.save(app, sender)?;

    let to = sender.to_string();
    let text = replies::list(&header, before, &reels, more);
    let cards: Vec<Card> = reels
        .iter()
        .filter_map(|reel| replies::card(reel, now()))
        .collect();
    let mut out = vec![text_to(sender, text)];
    if !cards.is_empty() {
        out.push(Outgoing::Cards { to, cards, more });
    }
    Ok(out)
}

fn header(
    db: &Db,
    ask: &Command,
    before: usize,
    reels: &[Reel],
    more: bool,
) -> anyhow::Result<String> {
    let counted = |total: u64, place: &str| {
        let line = replies::count_line(total, place, before, reels, now());
        Ok(line)
    };
    match ask {
        Command::Category(category) => {
            let counts = db.stats()?.by_category;
            let total = counts.iter().find(|(c, _)| c == category);
            let total = total.map_or(0, |(_, count)| *count);
            match category {
                Category::Missed => counted(total, " that I couldn't place"),
                category => counted(total, &format!(" in {}", category.label())),
            }
        }
        Command::Places(Some(words)) | Command::Search(words) => {
            Ok(replies::found_line(words, before, reels.len(), more))
        }
        _ => counted(db.stats()?.total, ""),
    }
}

/// The answer when there is nothing to list.
fn nothing(db: &Db, ask: &Command) -> anyhow::Result<String> {
    Ok(match ask {
        Command::Category(category) => format!("Nothing in {} yet.", category.label()),
        Command::Search(query) if !db.recent(1, 0)?.is_empty() => format!(
            "Nothing saved matches \"{}\". Try fewer words, or type recent.",
            reply_line(query, 60)
        ),
        _ => replies::WELCOME.to_string(),
    })
}

/// What is known about a reel, then the reel. A link goes alone, because that is
/// when Instagram shows what it leads to.
fn whole(app: &App, sender: &str, reel: &Reel) -> Vec<Outgoing> {
    let mut out = vec![text_to(sender, replies::info(reel, now()))];
    let has_link = reel
        .source_url
        .as_deref()
        .and_then(links::lasting)
        .is_some();
    match send_reel(app, sender, reel) {
        // Without a link or a video it would only repeat the details.
        Outgoing::Text { .. } if !has_link => {}
        reel => out.push(reel),
    }
    out
}

/// The best way to give a reel back: its page, else the stored video.
fn send_reel(app: &App, sender: &str, reel: &Reel) -> Outgoing {
    let id = reel.id;
    if let Some(link) = reel.source_url.as_deref().and_then(links::lasting) {
        return text_to(sender, link);
    }
    let why = match reel.video_path.as_deref() {
        None => "no video is stored for it",
        Some(path) if !files::is_video(path) => "it is a picture, not a video",
        Some(path) if files::resolve(&app.config.data_dir, path).is_none() => {
            "the stored video is missing"
        }
        Some(_) if app.config.public_base_url.is_none() || app.signer.is_none() => {
            "PUBLIC_BASE_URL is not set, so Instagram can't fetch videos from here"
        }
        Some(_) => {
            return Outgoing::Video {
                to: sender.to_string(),
                reel_id: id,
            };
        }
    };
    let details = replies::info(reel, now());
    text_to(
        sender,
        ellipsize(
            &format!("I can't send #{id} back: {why}.\n{details}"),
            replies::MAX_REPLY_BYTES,
        ),
    )
}
