//! Asks Meta or Zernio for new messages, for a server that has no public address
//! they could be delivered to, or a Meta app that is not published.

use std::{sync::Arc, time::Duration};

use tokio::sync::watch;

use crate::{error::StageError, instagram::Inbox};

use super::{App, blocking, incoming, stopped};

/// 15 of the 60 requests a minute that Zernio allows; replies need some too. Meta
/// allows two a second.
const EVERY: Duration = Duration::from_secs(4);
const LONGEST: Duration = Duration::from_secs(5 * 60);
fn failed(e: anyhow::Error) -> StageError {
    StageError::Transient(e)
}

/// One look at every conversation that changed. Handling a message twice does
/// nothing, so after a crash it is simply read again.
pub async fn look(app: &Arc<App>, inbox: &dyn Inbox) -> Result<(), StageError> {
    let conversations = inbox.conversations().await?;
    // Messages from before the bot was first connected are not answered.
    let start_key = format!("{}:start", inbox.name());
    let start = match app.db.kv_get(&start_key).map_err(failed)? {
        Some(start) => start,
        None => {
            // Times are the sender's own and all written alike, so they compare as text.
            let newest = conversations.iter().map(|c| c.updated_at.as_str()).max();
            let newest = newest.unwrap_or("0").to_string();
            app.db.kv_set(&start_key, &newest).map_err(failed)?;
            newest
        }
    };
    for conversation in conversations {
        let key = format!("{}:read:{}", inbox.name(), conversation.id);
        let kept = app.db.kv_get(&key).map_err(failed)?.unwrap_or_default();
        let (updated_at, read_to) = kept.split_once(' ').unwrap_or(("", &start));
        if conversation.updated_at <= start || conversation.updated_at == updated_at {
            continue;
        }
        app.note_follower(&conversation.person, conversation.follows);
        let mut read_to = read_to.to_string();
        for message in inbox.messages(&conversation.id).await? {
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
    Ok(())
}

pub async fn run(app: Arc<App>, inbox: Arc<dyn Inbox>, mut shutdown: watch::Receiver<bool>) {
    let mut wait = EVERY;
    loop {
        tokio::select! {
            result = look(&app, inbox.as_ref()) => match result {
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
