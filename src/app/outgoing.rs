//! Sends replies.

use std::{path::Path, time::Duration};

use futures_util::future::join_all;

use crate::{
    instagram::{Card, Messenger},
    media,
    types::{Reel, now},
};

use super::{App, files, links, replies};

/// Instagram accepts videos up to 25 MB.
const SEND_MAX_BYTES: u64 = 25_000_000;
const SEND_TIMEOUT: Duration = Duration::from_secs(60);
/// Somebody is waiting for the cards.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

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
    /// Their links and pictures are looked up when they are sent.
    Cards {
        to: String,
        reels: Vec<i64>,
        /// Whether there is a next page.
        more: bool,
    },
}

pub(super) fn text_to(to: &str, text: impl Into<String>) -> Outgoing {
    Outgoing::Text {
        to: to.to_string(),
        text: text.into(),
    }
}

pub async fn deliver(app: &App, outgoing: Vec<Outgoing>) {
    for item in outgoing {
        match item {
            Outgoing::Text { to, text } => send_text(app, &to, &text).await,
            Outgoing::Cards { to, reels, more } => send_cards(app, &to, &reels, more).await,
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
async fn send_cards(app: &App, to: &str, reels: &[i64], more: bool) {
    let Some(messenger) = &app.services.messenger else {
        return;
    };
    let reels = reels.iter().filter_map(|id| app.db.get_reel(*id).ok()?);
    let cards = join_all(reels.map(|reel| card(app, messenger.as_ref(), to, reel))).await;
    if cards.is_empty() {
        return;
    }
    match tokio::time::timeout(SEND_TIMEOUT, messenger.send_cards(to, &cards, more)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!(error = %app.redact(e), "could not send cards"),
        Err(_) => tracing::warn!("sending cards timed out"),
    }
}

/// With the page and the cover of a reel. A post shared in the chat comes without its
/// page: then with the file that was shared, and the thumbnail made of it.
async fn card(app: &App, messenger: &dyn Messenger, to: &str, reel: Reel) -> Card {
    let allowed = |url: &String| links::is_fetchable(url, &app.config.media_hosts);
    if let Some(link) = replies::link_of(&reel) {
        let cover = match &app.services.opener {
            Some(opener) => opener.cover(&link).await.filter(allowed),
            None => None,
        };
        return replies::card(&reel, now(), Some(link), "Watch", cover);
    }
    let file = async {
        let (message, index) = app.db.attachment(reel.id).ok()??;
        messenger.shared_file(to, &message, index).await
    };
    let picture = async {
        let thumbnail = app.config.data_dir.join(reel.thumbnail_path.as_deref()?);
        let jpeg = tokio::fs::read(thumbnail).await.ok()?;
        messenger.host_picture(&reel.id.to_string(), jpeg).await
    };
    let (file, picture) = tokio::join!(
        tokio::time::timeout(LOOKUP_TIMEOUT, file),
        tokio::time::timeout(LOOKUP_TIMEOUT, picture)
    );
    let file = file.ok().flatten().filter(allowed);
    let video = reel.video_path.as_deref().is_none_or(files::is_video);
    let action = if video { "Watch" } else { "Open" };
    replies::card(&reel, now(), file, action, picture.ok().flatten())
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
