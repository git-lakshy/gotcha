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
    files, incoming,
    outgoing::{Outgoing, text_to},
    replies,
    seen::{self, Fingerprint},
    text::reply_line,
};

/// How long somebody who joined counts as new.
const NEW_SECS: i64 = 600;

fn greeted(sender: &str) -> Fingerprint {
    Fingerprint::new(&["greeted", sender])
}

/// For somebody's first message, once.
pub(super) fn greet(app: &App, sender: &str) -> anyhow::Result<Option<Outgoing>> {
    let is_new = match app.db.joined_at(sender)? {
        Some(at) => now() - at < NEW_SECS,
        // The ones the operator listed never joined.
        None => app.db.library(sender).recent(1, 0)?.is_empty(),
    };
    if !is_new || seen::contains(&app.db, &greeted(sender))? {
        return Ok(None);
    }
    seen::insert(&app.db, &greeted(sender))?;
    Ok(Some(text_to(sender, replies::hello(app.follows(sender)))))
}

/// What is no command. Who has been greeted gets a hint a day at most: not every
/// "ok thanks" wants an answer.
fn talk(app: &App, sender: &str) -> anyhow::Result<Vec<Outgoing>> {
    let mut reply = greet(app, sender)?;
    if reply.is_none() {
        let newest = app.db.library(sender).recent(1, 0)?;
        reply = incoming::once_a_day(app, "hint", sender, replies::hint(newest.first()))?;
    }
    Ok(reply.into_iter().collect())
}

pub(super) fn run(app: &App, sender: &str, command: Command) -> anyhow::Result<Vec<Outgoing>> {
    let db = &app.db.library(sender);
    let no_reel = |number: i64| format!("No reel #{number}.");
    let reply = match command {
        Command::Help => replies::HELP.to_string(),
        Command::Usage(usage) => usage.to_string(),
        Command::Hello => return talk(app, sender),
        Command::Recent | Command::Category(_) | Command::Places(Some(_)) | Command::Search(_) => {
            return list(app, sender, command, Shown::default());
        }
        Command::More => {
            let Some(shown) = Shown::load(app, sender)? else {
                return Ok(vec![text_to(sender, replies::NOTHING_BEFORE)]);
            };
            let ask = commands::parse(&shown.ask, &db.own_folders()?);
            return list(app, sender, ask, shown);
        }
        Command::Stats => {
            let mut text = replies::stats(&db.stats()?);
            // The operator also sees how much there is in all.
            if app.config.allowed_senders.contains(sender) {
                let (reels, people) = (app.db.stats()?.total, app.db.people()?.len());
                text.push_str(&format!(
                    "\n\nEverybody together: {reels} reels, {people} people."
                ));
            }
            text
        }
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
        Command::Info(number) => match db.numbered(number)? {
            None => no_reel(number),
            Some(reel) => return Ok(whole(app, sender, &reel)),
        },
        Command::Pick(number) => {
            let Some(shown) = Shown::load(app, sender)? else {
                return Ok(vec![text_to(sender, replies::NOTHING_BEFORE)]);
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
            seen::remove(&app.db, &greeted(sender))?;
            files::remove_deleted(&app.config.data_dir, &deleted);
            format!(
                "Deleted {} reels and everything else I kept about you.",
                deleted.count
            )
        }
        Command::Delete(number) => match db.numbered(number)? {
            None => no_reel(number),
            Some(reel) => {
                let deleted = db.delete_reel(reel.id)?;
                files::remove_deleted(&app.config.data_dir, &deleted);
                format!("Deleted #{number}.")
            }
        },
        Command::Recat(number, category) => match db.numbered(number)? {
            None => no_reel(number),
            Some(reel) => {
                db.set_category(reel.id, category)?;
                format!("#{number} is now {}.", category.label())
            }
        },
        Command::UnknownCategory(name) => {
            let names: Vec<&str> = Category::ALL
                .into_iter()
                .chain(db.own_folders()?)
                .map(Category::label)
                .collect();
            format!(
                "There is no category {}. Choose: {}.",
                reply_line(&name, 40),
                names.join(", ")
            )
        }
        Command::Send(number) => match db.numbered(number)? {
            None => no_reel(number),
            Some(reel) => match give_back(app, sender, &reel) {
                Some(back) => return Ok(vec![back]),
                None => replies::info(&reel, now()),
            },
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
            ask => Ok(vec![text_to(sender, nothing(app, sender, &ask)?)]),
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
fn nothing(app: &App, sender: &str, ask: &Command) -> anyhow::Result<String> {
    let db = app.db.library(sender);
    Ok(match ask {
        Command::Category(category) => format!("Nothing in {} yet.", category.label()),
        Command::Search(query) if !db.recent(1, 0)?.is_empty() => format!(
            "Nothing saved matches \"{}\". Try fewer words, or type recent.",
            reply_line(query, 60)
        ),
        _ => replies::NOTHING_YET.to_string(),
    })
}

/// What is known about a reel, then the reel. A link goes alone, because that is
/// when Instagram shows what it leads to.
fn whole(app: &App, sender: &str, reel: &Reel) -> Vec<Outgoing> {
    let info = text_to(sender, replies::info(reel, now()));
    let back = give_back(app, sender, reel);
    [Some(info), back].into_iter().flatten().collect()
}

/// The best way to give a reel back: its page, else the stored video.
fn give_back(app: &App, sender: &str, reel: &Reel) -> Option<Outgoing> {
    if let Some(link) = replies::link_of(reel) {
        return Some(text_to(sender, link));
    }
    let path = reel.video_path.as_deref()?;
    files::resolve(&app.config.data_dir, path)?;
    let can_send = files::is_video(path) && app.config.public_base_url.is_some();
    (can_send && app.signer.is_some()).then(|| Outgoing::Video {
        to: sender.to_string(),
        reel_id: reel.id,
        number: reel.number,
    })
}
