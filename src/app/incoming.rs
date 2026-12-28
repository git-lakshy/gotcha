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
            answers::run(app, &sender, commands::parse(&text)).inspect_err(|_| {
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
