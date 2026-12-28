//! What the bot does with each webhook delivery.
//!
//! [`ingest`] does the storage work synchronously and returns the replies, so
//! the webhook can be acknowledged before anything is sent.

use std::{collections::HashSet, path::Path, time::Duration};

use futures_util::future::join_all;

use crate::{
    db::{Db, InsertOutcome, Joined, list_key},
    instagram::{Card, InboundEvent, only_senders, parse_events},
    media,
    search::SearchQuery,
    types::{Category, NewReel, Reel, ReelStatus, now, truncate},
};

use super::{
    App,
    commands::{self, Command},
    files, links, lock, replies,
    seen::{self, Fingerprint},
    text::{ellipsize, reply_line},
};

const MAX_CAPTION_BYTES: usize = 4000;
const MAX_NOTE_BYTES: usize = 2000;
const MAX_LINKS_PER_MESSAGE: usize = 10;
/// Instagram accepts videos up to 25 MB.
const SEND_MAX_BYTES: u64 = 25_000_000;
const SEND_TIMEOUT: Duration = Duration::from_secs(60);
const PAGE: u32 = crate::app::LIST_PAGE;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outgoing {
    Text {
        to: String,
        text: String,
    },
    Video {
        to: String,
        reel_id: i64,
    },
    /// Their pictures are looked up when they are sent.
    Cards {
        to: String,
        cards: Vec<Card>,
    },
}

fn text_to(to: &str, text: impl Into<String>) -> Outgoing {
    Outgoing::Text {
        to: to.to_string(),
        text: text.into(),
    }
}

/// Whether this event is one to act on. Strangers get no reply at all.
fn admits(app: &App, sender: &str, recipient: &str) -> bool {
    let account = app
        .config
        .instagram
        .as_ref()
        .and_then(|i| i.account_id.as_deref());
    if let Some(account) = account {
        if sender == account {
            return false;
        }
        if recipient != account {
            if first_time(app, format!("recipient {recipient}")) {
                tracing::warn!(recipient = ?recipient, "ignoring events for an account that is not IG_ACCOUNT_ID");
            }
            return false;
        }
    }
    if app.config.allows(sender) {
        return true;
    }
    if first_time(app, format!("sender {sender}")) {
        // Debug formatting escapes anything odd in the id.
        tracing::warn!(
            sender = ?truncate(sender, 64),
            "ignoring a sender who is not allowed; to allow them, add this id to ALLOWED_SENDER_IDS in .env, or set OPEN_SIGNUP=true to let everyone in, and restart"
        );
    }
    false
}

/// True once per `what`, with a ceiling so that strangers cannot grow memory.
fn first_time(app: &App, what: String) -> bool {
    let mut logged = lock(&app.strangers);
    logged.len() < 1000 && what.len() < 100 && logged.insert(what)
}

fn parties(event: &InboundEvent) -> (&str, &str, &str) {
    match event {
        InboundEvent::Media {
            sender_id,
            recipient_id,
            message_id,
            ..
        }
        | InboundEvent::Text {
            sender_id,
            recipient_id,
            message_id,
            ..
        }
        | InboundEvent::Deleted {
            sender_id,
            recipient_id,
            message_id,
        }
        | InboundEvent::Unsupported {
            sender_id,
            recipient_id,
            message_id,
        } => (sender_id, recipient_id, message_id),
    }
}

fn unsent(sender: &str, message_id: &str) -> Fingerprint {
    Fingerprint::new(&["unsent", sender, message_id])
}

fn handled(event: &InboundEvent) -> Fingerprint {
    let (sender, _, message_id) = parties(event);
    match event {
        InboundEvent::Media { index, .. } => {
            Fingerprint::new(&["media", sender, message_id, &index.to_string()])
        }
        InboundEvent::Text { .. } => Fingerprint::new(&["text", sender, message_id]),
        InboundEvent::Deleted { .. } => unsent(sender, message_id),
        InboundEvent::Unsupported { .. } => Fingerprint::new(&["unsupported", sender, message_id]),
    }
}

/// What the server does with one signed delivery: stores it if it is worth
/// keeping, then handles its events. An error means Meta should deliver again.
///
/// This works on the database while holding a lock, so call it off the async
/// runtime.
pub fn ingest(app: &App, body: &[u8]) -> anyhow::Result<(Vec<Outgoing>, bool)> {
    let events = match parse_events(body) {
        Ok(events) => events,
        // It is stored, and sending it again would not make it readable.
        Err(e) => {
            tracing::warn!(error = %app.redact(format!("{e:#}")), "unreadable webhook payload");
            app.db.store_raw_event(body, now())?;
            return Ok((Vec::new(), true));
        }
    };
    // Without a message id nothing can be deduplicated or unsent safely.
    let events: Vec<InboundEvent> = events
        .into_iter()
        .filter(|event| {
            let (sender, recipient, message_id) = parties(event);
            !message_id.is_empty() && admits(app, sender, recipient)
        })
        .collect();

    let _one_at_a_time = lock(&app.events);
    let mut replies = Vec::new();
    let mut newcomers = HashSet::new();
    let mut full = HashSet::new();
    for event in &events {
        let (sender, _, message_id) = parties(event);
        // Those the operator listed are in already and take nobody's place.
        if matches!(event, InboundEvent::Deleted { .. })
            || app.config.allowed_senders.contains(sender)
            || seen::contains(&app.db, &unsent(sender, message_id))?
        {
            continue;
        }
        match app.db.join(sender, now(), app.config.max_people)? {
            Joined::Before => {}
            Joined::Now => {
                newcomers.insert(sender.to_string());
            }
            Joined::Full => {
                // Said once, not to every message.
                if full.insert(sender.to_string()) && first_time(app, format!("full {sender}")) {
                    replies.push(text_to(sender, replies::FULL));
                }
            }
        }
    }
    let events: Vec<InboundEvent> = events
        .into_iter()
        .filter(|event| !full.contains(parties(event).0))
        .collect();
    // Only deliveries that say something new from an allowed sender are kept,
    // and never one that repeats a message which has been taken back.
    let mut fresh = false;
    let mut taken_back = false;
    for event in &events {
        let (sender, _, message_id) = parties(event);
        let gone = !matches!(event, InboundEvent::Deleted { .. })
            && seen::contains(&app.db, &unsent(sender, message_id))?;
        taken_back |= gone;
        fresh |= !gone && !seen::contains(&app.db, &handled(event))?;
    }
    if fresh && !taken_back {
        // Before the events: an unsend among them purges this copy too.
        let kept = only_senders(body, |sender| {
            app.config.allows(sender) && !full.contains(sender)
        });
        app.db.store_raw_event(&kept, now())?;
    }

    let mut ok = true;
    for event in events {
        match handle(app, event) {
            Ok(mut more) => {
                if let Some(Outgoing::Text { to, text }) = more.first_mut()
                    && text.starts_with("Saved ")
                    && newcomers.remove(to.as_str())
                {
                    text.push('\n');
                    text.push_str(replies::JOINED);
                }
                replies.extend(more);
            }
            Err(e) => {
                tracing::error!(error = %app.redact(format!("{e:#}")), "could not handle an event");
                ok = false;
            }
        }
    }
    Ok((replies, ok))
}

/// Handles one event from an allowed sender. An error means nothing was recorded
/// as handled, so the same delivery can be processed again.
fn handle(app: &App, event: InboundEvent) -> anyhow::Result<Vec<Outgoing>> {
    let (sender, _, message_id) = parties(&event);
    let (sender, message_id) = (sender.to_string(), message_id.to_string());
    let print = handled(&event);
    // An unsend can overtake a retried delivery of the message it removed.
    let unsent = unsent(&sender, &message_id);

    match event {
        InboundEvent::Deleted { .. } => {
            seen::insert(&app.db, &unsent)?;
            let deleted = app.db.delete_by_message(&sender, &message_id)?;
            files::remove_deleted(&app.config.data_dir, &deleted);
            if deleted.count > 0 {
                tracing::info!(count = deleted.count, "deleted reels for an unsent message");
            }
            if deleted.rewritten > 0 {
                app.work.notify_one();
            }
            Ok(Vec::new())
        }
        _ if seen::contains(&app.db, &unsent)? => Ok(Vec::new()),
        _ if seen::contains(&app.db, &print)? => Ok(Vec::new()),
        InboundEvent::Media {
            index,
            url,
            title,
            reel_video_id,
            note,
            ..
        } => {
            let (note_links, note) = links::split_links(note.as_deref().unwrap_or_default());
            let url = url
                .as_deref()
                .and_then(links::normalize)
                .map(|u| links::instagram_link(&u).unwrap_or(u))
                .or_else(|| note_links.into_iter().next());
            let reel = NewReel {
                sender_id: sender.clone(),
                message_id,
                attachment_index: index,
                reel_video_id: reel_video_id.filter(|v| !v.is_empty() && v.len() <= 128),
                source_url: url,
                caption: truncate(
                    title.as_deref().unwrap_or_default().trim(),
                    MAX_CAPTION_BYTES,
                )
                .to_string(),
                note: truncate(&note, MAX_NOTE_BYTES).to_string(),
            };
            let reply =
                if reel.source_url.is_none() && reel.caption.is_empty() && reel.note.is_empty() {
                    replies::NOTHING_TO_SAVE.to_string()
                } else if !within_limit(app, &sender)? {
                    replies::daily_limit(app.config.daily_limit)
                } else {
                    save_media(app, &reel)?
                };
            // Recorded only now: if storing failed, the retry must try again.
            seen::insert(&app.db, &print)?;
            Ok(vec![text_to(&sender, reply)])
        }
        InboundEvent::Text { text, .. } => {
            let (found, note) = links::split_links(&text);
            if !found.is_empty() {
                let reply = save_links(app, &sender, &message_id, found, &note)?;
                seen::insert(&app.db, &print)?;
                return Ok(vec![text_to(&sender, reply)]);
            }
            // Commands are recorded first, so a crash can lose one (the user
            // asks again) but never run a delete twice.
            seen::insert(&app.db, &print)?;
            run_command(app, &sender, commands::parse(&text)).inspect_err(|_| {
                if let Err(e) = seen::remove(&app.db, &print) {
                    tracing::warn!(error = %app.redact(e), "could not release a failed command");
                }
            })
        }
        InboundEvent::Unsupported { .. } => {
            seen::insert(&app.db, &print)?;
            Ok(vec![text_to(&sender, replies::UNSUPPORTED)])
        }
    }
}

/// Counts one more reel for the day. People listed by the operator have no limit.
fn within_limit(app: &App, sender: &str) -> anyhow::Result<bool> {
    if app.config.allowed_senders.contains(sender) {
        return Ok(true);
    }
    app.db
        .charge(sender, now() / 86_400, app.config.daily_limit)
}

fn save_media(app: &App, reel: &NewReel) -> anyhow::Result<String> {
    let url = reel.source_url.as_deref();
    Ok(match app.db.insert_reel(reel)? {
        InsertOutcome::Inserted(id) => {
            app.work.notify_one();
            match url {
                None => {
                    format!("Saved #{id} from its text only (Instagram sent no video), processing.")
                }
                // A page rather than a media file: it is kept as a link.
                Some(u)
                    if app.services.opener.is_none()
                        && links::lasting(u).is_some()
                        && reel.caption.is_empty()
                        && reel.note.is_empty() =>
                {
                    format!("Saved #{id}.\n{}", replies::LINK_TIP)
                }
                Some(_) => format!("Saved #{id}, processing."),
            }
        }
        seen => already_saved(app, seen, url, !reel.note.is_empty())?,
    })
}

fn already_saved(
    app: &App,
    outcome: InsertOutcome,
    url: Option<&str>,
    with_note: bool,
) -> anyhow::Result<String> {
    let id = outcome.id();
    let reel = app.db.get_reel(id)?;
    let updated = matches!(outcome, InsertOutcome::Updated(_));
    let failed = reel
        .as_ref()
        .is_some_and(|r| r.status == ReelStatus::Failed);
    // Sharing a reel that failed again brings a link that still works, and new
    // words give it something to be filed by.
    if failed && (url.is_some() || updated) {
        // The stored file may be why it failed, so a fresh download replaces it.
        let drop_media = url.is_some_and(|u| links::lasting(u).is_none());
        if app.db.revive_failed(id, url, drop_media)? {
            if drop_media {
                files::remove_reel_files(&app.config.data_dir, id);
            }
            app.work.notify_one();
            return Ok(format!("Trying #{id} again."));
        }
    }
    Ok(match outcome {
        InsertOutcome::Updated(_) => {
            app.work.notify_one();
            if with_note {
                format!("Added your note to #{id}.")
            } else {
                format!("Already saved as #{id}.")
            }
        }
        InsertOutcome::NoteFull(_) => {
            format!("Already saved as #{id}. Its note is full, so I couldn't add that.")
        }
        _ => format!("Already saved as #{id}."),
    })
}

fn save_links(
    app: &App,
    sender: &str,
    message_id: &str,
    found: Vec<String>,
    note: &str,
) -> anyhow::Result<String> {
    let mut lines = Vec::new();
    for (index, link) in (0u32..).zip(found.into_iter().take(MAX_LINKS_PER_MESSAGE)) {
        if !within_limit(app, sender)? {
            lines.push(replies::daily_limit(app.config.daily_limit));
            break;
        }
        let outcome = app.db.insert_reel(&NewReel {
            sender_id: sender.to_string(),
            message_id: message_id.to_string(),
            attachment_index: index,
            source_url: Some(link.clone()),
            note: truncate(note, MAX_NOTE_BYTES).to_string(),
            ..NewReel::default()
        })?;
        lines.push(match outcome {
            InsertOutcome::Inserted(id) => {
                app.work.notify_one();
                match app.services.opener {
                    Some(_) => format!("Saved #{id}, processing."),
                    None => format!("Saved #{id}."),
                }
            }
            seen => already_saved(app, seen, Some(&link), !note.is_empty())?,
        });
    }
    if note.is_empty() && app.services.opener.is_none() {
        lines.push(replies::LINK_TIP.to_string());
    }
    Ok(lines.join("\n"))
}

fn run_command(app: &App, sender: &str, command: Command) -> anyhow::Result<Vec<Outgoing>> {
    // Everything a person asks for is answered from their own library.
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
        let reels = db.recent(PAGE, page * PAGE)?;
        let count = reels.len();
        found.extend(reels.into_iter().filter(|r| !r.places.is_empty()));
        if count < PAGE as usize || found.len() >= 50 {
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
        // An apology with everything that was just said.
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

pub async fn deliver(app: &App, outgoing: Vec<Outgoing>) {
    for item in outgoing {
        match item {
            Outgoing::Text { to, text } => send_text(app, &to, &text).await,
            Outgoing::Cards { to, cards } => send_cards(app, &to, cards).await,
            Outgoing::Video { to, reel_id } => {
                if let Err(e) = send_video(app, &to, reel_id).await {
                    tracing::warn!(reel = reel_id, error = %app.redact(format!("{e:#}")), "could not send a video");
                    let text =
                        format!("I couldn't send the video for #{reel_id}. Try info {reel_id}.");
                    send_text(app, &to, &text).await;
                }
            }
        }
    }
}

/// Extra to a list that has been sent, so a failure is only logged.
async fn send_cards(app: &App, to: &str, mut cards: Vec<Card>) {
    let Some(messenger) = &app.services.messenger else {
        return;
    };
    if let Some(opener) = &app.services.opener {
        let covers = join_all(cards.iter().map(|card| opener.cover(&card.link))).await;
        for (card, cover) in cards.iter_mut().zip(covers) {
            card.picture = cover.filter(|url| links::is_fetchable(url, &app.config.media_hosts));
        }
    }
    match tokio::time::timeout(SEND_TIMEOUT, messenger.send_cards(to, &cards)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!(error = %app.redact(e), "could not send cards"),
        Err(_) => tracing::warn!("sending cards timed out"),
    }
}

pub async fn send_text(app: &App, to: &str, text: &str) {
    let Some(messenger) = &app.services.messenger else {
        return;
    };
    match tokio::time::timeout(SEND_TIMEOUT, messenger.send_text(to, text)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!(error = %app.redact(e), "could not send a reply"),
        Err(_) => tracing::warn!("sending a reply timed out"),
    }
}

async fn send_video(app: &App, to: &str, reel_id: i64) -> anyhow::Result<()> {
    use anyhow::Context;

    let messenger = app
        .services
        .messenger
        .as_ref()
        .context("Instagram is not configured")?;
    let signer = app.signer.as_ref().context("no signing key")?;
    let base = app
        .config
        .public_base_url
        .as_deref()
        .context("no PUBLIC_BASE_URL")?;
    let data = &app.config.data_dir;
    let reel = app.db.get_reel(reel_id)?.context("the reel is gone")?;
    let stored = reel.video_path.context("no stored video")?;
    let source = files::resolve(data, &stored).context("the stored video is missing")?;

    prepare_for_sending(app, to, reel_id, &source).await?;

    let url = signer
        .url(base, reel_id, now())
        .context("could not sign the link")?;
    tokio::time::timeout(SEND_TIMEOUT, messenger.send_video(to, &url))
        .await
        .context("sending the video timed out")??;
    Ok(())
}

async fn prepare_for_sending(
    app: &App,
    to: &str,
    reel_id: i64,
    source: &Path,
) -> anyhow::Result<()> {
    let data = &app.config.data_dir;
    let original = tokio::fs::metadata(source).await?;
    let accepted = matches!(
        files::content_type(source),
        Some("video/mp4" | "video/quicktime" | "video/webm")
    );
    if original.len() <= SEND_MAX_BYTES && accepted {
        files::remove(data, &files::send_rel(reel_id));
        return Ok(());
    }

    let _one_at_a_time = app.compress.acquire().await?;
    let cached = data.join(files::send_rel(reel_id));
    let fresh = match tokio::fs::metadata(&cached).await {
        Ok(m) => m.len() <= SEND_MAX_BYTES && m.modified()? >= original.modified()?,
        Err(_) => false,
    };
    if fresh {
        return Ok(());
    }
    let notice = format!("Shrinking the video for #{reel_id}; this can take a few minutes.");
    send_text(app, to, &notice).await;
    let part = data.join(files::send_part_rel(reel_id));
    files::remove(data, &files::send_part_rel(reel_id));
    let result = media::compress_video(source, &part, SEND_MAX_BYTES).await;
    if let Err(e) = result {
        files::remove(data, &files::send_part_rel(reel_id));
        return Err(e.into());
    }
    tokio::fs::rename(&part, &cached).await?;
    if app.db.get_reel(reel_id)?.is_none() {
        files::remove_reel_files(data, reel_id);
        anyhow::bail!("the reel was deleted");
    }
    Ok(())
}
