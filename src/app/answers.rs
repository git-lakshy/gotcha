//! Answers commands and searches, each person from their own library.

use crate::{
    db::{Db, list_key},
    instagram::Card,
    search::SearchQuery,
    types::{Category, Reel, now, truncate},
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
        Command::Recent => {
            let reels = db.recent(replies::MAX_RESULTS as u32, 0)?;
            if reels.is_empty() {
                replies::WELCOME.to_string()
            } else {
                let header = replies::count_line(db.stats()?.total, "", &reels, now());
                return show(app, sender, &header, &reels);
            }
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
        Command::Category(category) => {
            let reels = db.by_category(category, replies::MAX_RESULTS as u32)?;
            if reels.is_empty() {
                format!("Nothing in {} yet.", category.label())
            } else {
                let counts = db.stats()?.by_category;
                let total = counts.iter().find(|(c, _)| *c == category);
                let place = match category {
                    Category::Missed => " that I couldn't place".to_string(),
                    category => format!(" in {}", category.label()),
                };
                let total = total.map_or(reels.len() as u64, |(_, n)| *n);
                let header = replies::count_line(total, &place, &reels, now());
                return show(app, sender, &header, &reels);
            }
        }
        Command::Places(None) => replies::places(&reels_with_places(db)?),
        Command::Places(Some(city)) => {
            let reels = db.by_place(&city, replies::MAX_RESULTS as u32 + 1)?;
            if reels.is_empty() {
                // "places waterfall" is more likely a search than a town.
                return search(app, sender, &format!("places {city}"));
            } else {
                let header = found_header(&city, &reels);
                return show(app, sender, &header, &reels);
            }
        }
        Command::Search(query) => return search(app, sender, &query),
        Command::Info(id) => match db.get_reel(id)? {
            None => no_reel(id),
            Some(reel) => return Ok(whole(app, sender, &reel)),
        },
        Command::Pick(number) => {
            let list = app.db.kv_get(&list_key(sender))?.unwrap_or_default();
            let id = list.split(',').nth(number.saturating_sub(1));
            match id.and_then(|id| id.parse().ok()) {
                None if list.is_empty() => return search(app, sender, &number.to_string()),
                None => format!(
                    "The last list has {} reels. Send a number from it.",
                    list.split(',').count()
                ),
                Some(id) => match db.get_reel(id)? {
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

fn search(app: &App, sender: &str, query: &str) -> anyhow::Result<Vec<Outgoing>> {
    let db = &app.db.library(sender);
    let query = truncate(query, commands::MAX_QUERY_BYTES);
    let reels = db.search(
        &SearchQuery {
            text: query,
            category: None,
        },
        replies::MAX_RESULTS as u32 + 1,
    )?;
    if !reels.is_empty() {
        return show(app, sender, &found_header(query, &reels), &reels);
    }
    let reply = if db.recent(1, 0)?.is_empty() {
        replies::WELCOME.to_string()
    } else {
        format!(
            "Nothing saved matches \"{}\". Try fewer words, or type recent.",
            reply_line(query, 60)
        )
    };
    Ok(vec![text_to(sender, reply)])
}

/// `reels` may hold one more than is shown.
fn found_header(query: &str, reels: &[Reel]) -> String {
    let shown = reels.len().min(replies::MAX_RESULTS);
    replies::found_line(query, shown, reels.len() > shown)
}

/// A list, remembered so that a number picks from it, and the same reels as cards.
fn show(app: &App, sender: &str, header: &str, reels: &[Reel]) -> anyhow::Result<Vec<Outgoing>> {
    let shown = reels.get(..replies::MAX_RESULTS).unwrap_or(reels);
    let ids: Vec<String> = shown.iter().map(|r| r.id.to_string()).collect();
    app.db.kv_set(&list_key(sender), &ids.join(","))?;
    let mut out = vec![text_to(sender, replies::list(header, shown))];
    let cards: Vec<Card> = shown
        .iter()
        .filter_map(|r| replies::card(r, now()))
        .collect();
    if !cards.is_empty() {
        let to = sender.to_string();
        out.push(Outgoing::Cards { to, cards });
    }
    Ok(out)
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
