//! What a message does: it is saved, or it is a command to answer.
//!
//! [`ingest`] does the storage work synchronously and returns the replies, so
//! that a delivery can be acknowledged before anything is sent.

use std::collections::HashSet;

use crate::{
    db::{InsertOutcome, Joined},
    instagram::{InboundEvent, parse_events},
    types::{NewReel, ReelStatus, now, truncate},
};

use super::{
    App, answers, commands, files, links, lock,
    outgoing::{Outgoing, text_to},
    replies,
    seen::{self, Fingerprint},
};

const MAX_CAPTION_BYTES: usize = 4000;
const MAX_NOTE_BYTES: usize = 2000;
const MAX_LINKS_PER_MESSAGE: usize = 10;

const INVITED: &str = "invited";
const NO_ROOM: &str = "no room";

enum Who {
    Allowed,
    Stranger,
    /// The bot itself, or somebody writing to another account.
    Nobody,
}

fn who(app: &App, sender: &str, recipient: &str) -> anyhow::Result<Who> {
    let account = app
        .config
        .instagram
        .as_ref()
        .and_then(|i| i.account_id.as_deref());
    if let Some(account) = account {
        if sender == account {
            return Ok(Who::Nobody);
        }
        if recipient != account {
            if first_time(app, format!("recipient {recipient}")) {
                tracing::warn!(recipient = ?recipient, "ignoring events for an account that is not IG_ACCOUNT_ID");
            }
            return Ok(Who::Nobody);
        }
    }
    if app.allows(sender)? {
        return Ok(Who::Allowed);
    }
    if first_time(app, format!("sender {sender}")) {
        // Debug formatting escapes anything odd in the id.
        tracing::warn!(
            sender = ?truncate(sender, 64),
            "a sender who is not allowed; to allow them, add this id to ALLOWED_SENDER_IDS in .env, or set OPEN_SIGNUP=true to let everyone in, and restart"
        );
    }
    Ok(Who::Stranger)
}

/// What somebody was told today.
fn told(what: &str, sender: &str) -> Fingerprint {
    let day = (now() / 86_400).to_string();
    Fingerprint::new(&[what, sender, &day])
}

/// Whether nothing this person writes today would change anything. Reading it would
/// only use up requests, which spam must not take from everybody else. Who is `waiting`
/// on the waitlist gets in, unless there was no room today.
pub(super) fn is_settled(app: &App, sender: &str, waiting: bool) -> anyhow::Result<bool> {
    if app.allows(sender)? {
        return Ok(false);
    }
    if app.config.waitlist.is_none() {
        return Ok(lock(&app.strangers).contains(&format!("sender {sender}")));
    }
    Ok(seen::contains(&app.db, &told(NO_ROOM, sender))?
        || !waiting && seen::contains(&app.db, &told(INVITED, sender))?)
}

pub(super) fn once_a_day(
    app: &App,
    what: &str,
    sender: &str,
    text: String,
) -> anyhow::Result<Option<Outgoing>> {
    Ok((!told_today(app, what, sender)?).then(|| text_to(sender, text)))
}

/// Whether they were told this today. From now on they were.
fn told_today(app: &App, what: &str, sender: &str) -> anyhow::Result<bool> {
    let print = told(what, sender);
    if seen::contains(&app.db, &print)? {
        return Ok(true);
    }
    seen::insert(&app.db, &print)?;
    Ok(false)
}

/// The way in for somebody who is not allowed. Without a waitlist they get no reply.
fn invite(app: &App, sender: &str) -> anyhow::Result<Option<Outgoing>> {
    let Some(waitlist) = &app.config.waitlist else {
        return Ok(None);
    };
    let text = replies::waitlist(&waitlist.page, app.follows(sender));
    once_a_day(app, INVITED, sender, text)
}

/// Gives somebody a place. If there is none left, returns what to tell them.
pub(super) fn admit(app: &App, sender: &str) -> anyhow::Result<Option<Outgoing>> {
    match app.db.join(sender, now(), app.config.max_people)? {
        Joined::Now | Joined::Before => Ok(None),
        Joined::Full => once_a_day(app, NO_ROOM, sender, replies::FULL.to_string()),
    }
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

/// What the server does with one signed delivery. An error means it should be
/// delivered again.
///
/// This works on the database while holding a lock, so call it off the async
/// runtime.
pub fn ingest(app: &App, body: &[u8]) -> anyhow::Result<(Vec<Outgoing>, bool)> {
    let events = match parse_events(body) {
        Ok(events) => events,
        // Sending it again would not make it readable.
        Err(e) => {
            tracing::warn!(error = %app.redact(format!("{e:#}")), "unreadable webhook payload");
            return Ok((Vec::new(), true));
        }
    };
    // Without a message id nothing can be deduplicated or unsent safely.
    let (mut allowed, mut strangers) = (Vec::new(), HashSet::new());
    for event in events {
        let (sender, recipient, message_id) = parties(&event);
        if message_id.is_empty() {
            continue;
        }
        match who(app, sender, recipient)? {
            Who::Allowed => allowed.push(event),
            // Taking a message back asks for nothing.
            Who::Stranger if !matches!(event, InboundEvent::Deleted { .. }) => {
                strangers.insert(sender.to_string());
            }
            Who::Stranger | Who::Nobody => {}
        }
    }
    let events = allowed;

    let _one_at_a_time = lock(&app.events);
    let mut replies = Vec::new();
    for sender in &strangers {
        replies.extend(invite(app, sender)?);
    }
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
        replies.extend(admit(app, sender)?);
        if !app.db.has_joined(sender)? {
            full.insert(sender.to_string());
        }
    }
    let events: Vec<InboundEvent> = events
        .into_iter()
        .filter(|event| !full.contains(parties(event).0))
        .collect();

    let mut ok = true;
    for event in events {
        match handle(app, event) {
            Ok(more) => replies.extend(more),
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
            let greeting = answers::greet(app, &sender)?;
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
                    Some(replies::NOTHING_TO_SAVE.to_string())
                } else if !within_limit(app, &sender)? {
                    over_the_limit(app, &sender)?
                } else {
                    save_media(app, &reel)?
                };
            // Recorded only now: if storing failed, the retry must try again.
            seen::insert(&app.db, &print)?;
            Ok(greeting
                .into_iter()
                .chain(reply.map(|r| text_to(&sender, r)))
                .collect())
        }
        InboundEvent::Text { text, .. } => {
            let (found, note) = links::split_links(&text);
            if !found.is_empty() {
                let greeting = answers::greet(app, &sender)?;
                let reply = save_links(app, &sender, &message_id, found, &note)?;
                seen::insert(&app.db, &print)?;
                let reply = reply.map(|r| text_to(&sender, r));
                return Ok(greeting.into_iter().chain(reply).collect());
            }
            // Commands are recorded first, so a crash can lose one (the user
            // asks again) but never run a delete twice.
            seen::insert(&app.db, &print)?;
            let folders = app.db.library(&sender).own_folders()?;
            answers::run(app, &sender, commands::parse(&text, &folders)).inspect_err(|_| {
                if let Err(e) = seen::remove(&app.db, &print) {
                    tracing::warn!(error = %app.redact(e), "could not release a failed command");
                }
            })
        }
        InboundEvent::Unsupported { .. } => {
            seen::insert(&app.db, &print)?;
            let greeting = answers::greet(app, &sender)?;
            Ok(vec![
                greeting.unwrap_or_else(|| text_to(&sender, replies::UNSUPPORTED)),
            ])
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

fn over_the_limit(app: &App, sender: &str) -> anyhow::Result<Option<String>> {
    let limit = app.config.daily_limit;
    Ok((!told_today(app, "limit", sender)?).then(|| replies::daily_limit(limit)))
}

/// Saving gets no reply. The worker says so if it fails.
fn save_media(app: &App, reel: &NewReel) -> anyhow::Result<Option<String>> {
    match app.db.insert_reel(reel)? {
        InsertOutcome::Inserted(_) => {
            app.work.notify_one();
            Ok(None)
        }
        seen => already_saved(app, seen, reel.source_url.as_deref()),
    }
}

fn already_saved(
    app: &App,
    outcome: InsertOutcome,
    url: Option<&str>,
) -> anyhow::Result<Option<String>> {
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
            return Ok(None);
        }
    }
    if updated {
        app.work.notify_one();
    }
    let full = reel.filter(|_| matches!(outcome, InsertOutcome::NoteFull(_)));
    Ok(full.map(|r| format!("Unable to add that to #{}: its note is full.", r.number)))
}

fn save_links(
    app: &App,
    sender: &str,
    message_id: &str,
    found: Vec<String>,
    note: &str,
) -> anyhow::Result<Option<String>> {
    let mut lines = Vec::new();
    for (index, link) in (0u32..).zip(found.into_iter().take(MAX_LINKS_PER_MESSAGE)) {
        if !within_limit(app, sender)? {
            lines.extend(over_the_limit(app, sender)?);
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
        match outcome {
            InsertOutcome::Inserted(_) => app.work.notify_one(),
            seen => lines.extend(already_saved(app, seen, Some(&link))?),
        }
    }
    Ok((!lines.is_empty()).then(|| lines.join("\n")))
}
