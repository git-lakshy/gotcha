//! Asks Zernio for new messages, for a server that has no public address they
//! could be delivered to.

use std::{sync::Arc, time::Duration};

use tokio::sync::watch;

use crate::{
    error::StageError,
    instagram::zernio::{Conversation, Zernio},
};

use super::{App, blocking, incoming, stopped};

/// 15 of the 60 requests a minute that Zernio allows; replies need some too.
const EVERY: Duration = Duration::from_secs(4);
const LONGEST: Duration = Duration::from_secs(5 * 60);
/// Messages from before the bot was first connected are not answered.
const START: &str = "zernio:start";
/// The newest change that has been dealt with.
const SEEN: &str = "zernio:seen";

fn failed(e: anyhow::Error) -> StageError {
    StageError::Transient(e)
}

fn place(conversation: &str) -> String {
    format!("zernio:read:{conversation}")
}

/// Whether they are on the waitlist. `None` if that cannot be found out now.
async fn is_waiting(app: &App, conversation: &Conversation) -> Option<bool> {
    let Some(waitlist) = &app.services.waitlist else {
        return Some(false);
    };
    match waitlist.has(&conversation.username).await {
        Ok(on) => Some(on),
        Err(e) => {
            tracing::warn!(error = %app.redact(&e), "could not look at the waitlist");
            (!e.is_transient()).then_some(false)
        }
    }
}

/// One look at every conversation that changed. Handling a message twice does
/// nothing, so after a crash it is simply read again.
pub async fn look(app: &Arc<App>, zernio: &Zernio) -> Result<(), StageError> {
    let started = app.db.kv_get(START).map_err(failed)?;
    let seen = app.db.kv_get(SEEN).map_err(failed)?.or(started.clone());
    let conversations = zernio.conversations(seen.as_deref()).await?;
    let newest = conversations.iter().map(|c| c.updated_at.clone()).max();
    let start = match started {
        Some(start) => start,
        None => {
            // Times are Zernio's own and all written alike, so they compare as text.
            let start = newest.clone().unwrap_or("0".to_string());
            app.db.kv_set(START, &start).map_err(failed)?;
            start
        }
    };
    let mut trouble = None;
    let mut waitlist_down = false;
    for conversation in conversations {
        let key = place(&conversation.id);
        let kept = app.db.kv_get(&key).map_err(failed)?.unwrap_or_default();
        let (updated_at, read_to) = kept.split_once(' ').unwrap_or(("", &start));
        if conversation.updated_at <= start || conversation.updated_at == updated_at {
            continue;
        }
        app.note_follower(&conversation.person, conversation.follows);
        let mut waiting = false;
        if !app.allows(&conversation.person).map_err(failed)? {
            // Without an answer they are left for the next look. One such wait is
            // enough for everybody else.
            let answer = if waitlist_down {
                None
            } else {
                is_waiting(app, &conversation).await
            };
            let Some(on) = answer else {
                waitlist_down = true;
                continue;
            };
            waiting = on;
        }
        if incoming::is_settled(app, &conversation.person, waiting).map_err(failed)? {
            // What they wrote meanwhile is not answered later on, all at once.
            let at = &conversation.updated_at;
            app.db.kv_set(&key, &format!("{at} {at}")).map_err(failed)?;
            continue;
        }
        let mut read_to = read_to.to_string();
        let mut messages = match zernio.messages(&conversation.id).await {
            Ok(messages) => messages,
            // One that cannot be read must not keep the others waiting.
            Err(e) => {
                tracing::warn!(error = %app.redact(&e), "could not read a conversation");
                if e.is_transient() {
                    trouble = Some(e);
                    continue;
                }
                Vec::new()
            }
        };
        if waiting {
            // A new message asks for a place. The bot's own answer to "forget me" does not.
            messages.retain(|m| m.sent_at > read_to && !m.deleted);
            if !messages.is_empty() {
                let person = conversation.person.clone();
                let full = blocking(app, move |app| incoming::admit(app, &person))
                    .await
                    .map_err(failed)?;
                app.spawn_delivery(full.into_iter().collect());
            }
            if !app.allows(&conversation.person).map_err(failed)? {
                messages.clear();
            }
        }
        for message in messages {
            if message.sent_at < read_to && !message.deleted {
                continue;
            }
            // Beside the time of this line, how long it took to get here.
            tracing::debug!(sent_at = %message.sent_at, "read a message");
            read_to = read_to.max(message.sent_at);
            let body = message.body.to_string();
            let (replies, ok) = blocking(app, move |app| incoming::ingest(app, body.as_bytes()))
                .await
                .map_err(failed)?;
            app.spawn_delivery(replies);
            if !ok {
                return Err(StageError::Transient(anyhow::anyhow!(
                    "a message could not be handled"
                )));
            }
        }
        app.db
            .kv_set(&key, &format!("{} {read_to}", conversation.updated_at))
            .map_err(failed)?;
    }
    if let Some(e) = trouble {
        return Err(e);
    }
    if waitlist_down {
        return Ok(());
    }
    if let Some(newest) = newest.filter(|n| seen.as_ref().is_none_or(|seen| n > seen)) {
        app.db.kv_set(SEEN, &newest).map_err(failed)?;
    }
    Ok(())
}

pub async fn run(app: Arc<App>, zernio: Arc<Zernio>, mut shutdown: watch::Receiver<bool>) {
    let mut wait = EVERY;
    loop {
        tokio::select! {
            result = look(&app, &zernio) => match result {
                Ok(()) => wait = EVERY,
                Err(e) => {
                    wait = (wait * 2).min(LONGEST);
                    tracing::warn!(error = %app.redact(e), "could not look for messages");
                }
            },
            () = stopped(&mut shutdown) => break,
        }
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = stopped(&mut shutdown) => break,
        }
    }
}
