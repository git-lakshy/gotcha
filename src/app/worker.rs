//! Turns queued reels into searchable ones.
//!
//! The rule throughout: keep the reel findable. A stage that cannot succeed is
//! skipped and whatever text is left is still filed.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::anyhow;
use tokio::{sync::watch, task::JoinHandle};

use crate::{
    db::Job,
    download::MediaType,
    error::StageError,
    instagram::public::Opened,
    media,
    models::{prompt::MAX_FRAMES as MAX_PICTURES, routes},
    types::{
        Category, ExtractedPlace, Extraction, ExtractionInput, MAX_OWN, Reel, ReelStatus, now,
    },
};

use super::{App, files, links, lock, outgoing, replies, stopped, text::one_line};

pub const MAX_ATTEMPTS: u32 = 5;
/// The longest one attempt may run: a 10 minute download, then ffmpeg and each of
/// the models. Shorter than the lease, which cannot be renewed.
const JOB_TIMEOUT: Duration = Duration::from_secs(60 * 60);
pub const LEASE_SECS: i64 = 70 * 60;
const POLL: Duration = Duration::from_secs(5);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(20);
/// One frame per this much video, so that every item of a "10 places" reel is
/// seen. At this size the words on them stay legible.
const SECS_PER_FRAME: f64 = 1.5;
const MIN_FRAMES: f64 = 8.0;
const MAX_FRAMES: f64 = 40.0;
const FRAMES_PER_PICTURE: usize = 2;
const FRAME_MAX_SIDE: u32 = 640;

pub fn retry_delay(attempts: u32) -> Option<i64> {
    match attempts {
        0 | 1 => Some(60),
        2 => Some(5 * 60),
        3 => Some(30 * 60),
        4 => Some(2 * 60 * 60),
        _ => None,
    }
}

enum Done {
    Gone,
    /// Kept as a link that nothing is known about.
    LinkOnly,
    /// Filed; the sender is told if they have not been. `caption_only` means that
    /// nothing in the video was looked at.
    Filed {
        caption_only: bool,
    },
}

struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn db_error(e: anyhow::Error) -> StageError {
    StageError::Transient(e)
}

/// Marks a reel as being worked on until dropped.
struct Busy<'a>(&'a App, i64);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        lock(&self.0.busy).remove(&self.1);
    }
}

fn claim(app: &App) -> anyhow::Result<Option<(Job, Busy<'_>)>> {
    // Held across the claim, so that no other worker can take the same reel.
    let mut busy = lock(&app.busy);
    let Some(job) = app.db.claim_job(now(), LEASE_SECS, &busy)? else {
        return Ok(None);
    };
    busy.insert(job.reel_id);
    Ok(Some((job, Busy(app, job.reel_id))))
}

/// `home` is the route to try first.
pub async fn run_one(app: &Arc<App>, home: usize) -> anyhow::Result<bool> {
    let Some((job, _busy)) = claim(app)? else {
        return Ok(false);
    };
    // There may be more for the next worker.
    app.work.notify_one();
    run_job(app, job, home).await?;
    Ok(true)
}

pub async fn run_job(app: &Arc<App>, job: Job, home: usize) -> anyhow::Result<()> {
    let before = app.db.get_reel(job.reel_id)?;

    // A job that keeps killing the process would otherwise be retried for ever.
    let result = if job.attempts > MAX_ATTEMPTS {
        Err(StageError::permanent(anyhow!("interrupted too many times")))
    } else {
        let task_app = Arc::clone(app);
        let mut task = AbortOnDrop(tokio::spawn(async move {
            let last = job.attempts >= MAX_ATTEMPTS;
            tokio::time::timeout(JOB_TIMEOUT, attempt(&task_app, job, home, last))
                .await
                .unwrap_or_else(|_| Err(StageError::transient(anyhow!("timed out"))))
        }));
        // A panic surfaces here as a JoinError and stays inside this job.
        (&mut task.0)
            .await
            .unwrap_or_else(|e| Err(StageError::transient(anyhow!("processing crashed: {e}"))))
    };

    settle(app, job, before.as_ref(), result).await
}

pub async fn run(app: Arc<App>, home: usize, mut shutdown: watch::Receiver<bool>) {
    while !*shutdown.borrow() {
        let step = run_one(&app, home);
        tokio::pin!(step);
        let worked = tokio::select! {
            worked = &mut step => worked,
            () = stopped(&mut shutdown) => {
                // Give the current job a moment; the lease is released at next start.
                match tokio::time::timeout(SHUTDOWN_GRACE, &mut step).await {
                    Ok(worked) => worked,
                    Err(_) => break,
                }
            }
        };
        match worked {
            Ok(true) => continue,
            Ok(false) => {}
            Err(e) => {
                tracing::error!(error = %app.redact(format!("{e:#}")), "worker could not use the database")
            }
        }
        tokio::select! {
            () = app.work.notified() => {}
            () = tokio::time::sleep(POLL) => {}
            () = stopped(&mut shutdown) => break,
        }
    }
}

fn has_extraction(reel: &Reel) -> bool {
    reel.status == ReelStatus::Ready || !reel.summary.is_empty()
}

async fn settle(
    app: &Arc<App>,
    job: Job,
    before: Option<&Reel>,
    result: Result<Done, StageError>,
) -> anyhow::Result<()> {
    let mut notify = None;
    // Whether the job is over and was still the reel's current one.
    let mut finished = false;
    // Set when the reel was filed, with whether only its text could be used.
    let mut filed = None;
    let sender = before.map(|r| r.sender_id.clone());
    match result {
        Ok(done) => {
            let closed = app.db.complete_job(job.id)?;
            finished = closed.existed;
            match done {
                Done::Filed { caption_only } if closed.notify => filed = Some(caption_only),
                Done::LinkOnly if closed.notify => {
                    notify = sender.map(|to| (to, replies::link_only(job.reel_id)));
                }
                _ => {}
            }
        }
        Err(StageError::Later(at, e)) => {
            tracing::warn!(reel = job.reel_id, error = %app.redact(e), "put off");
            if app.db.put_off_job(job.id, at)? {
                notify = sender.map(|to| (to, replies::put_off(job.reel_id)));
            }
        }
        Err(e) => {
            let error = app.redact(&e);
            match retry_delay(job.attempts).filter(|_| e.is_transient()) {
                Some(delay) => {
                    tracing::warn!(reel = job.reel_id, attempt = job.attempts, %error, "will retry");
                    app.db.fail_job(job.id, &error, Some(now() + delay))?;
                }
                // Reprocessing failed, but what was there before is still good.
                None if before.is_some_and(has_extraction) => {
                    tracing::warn!(reel = job.reel_id, %error, "reprocessing failed; keeping the old result");
                    // Not if the reel has been queued again meanwhile.
                    if app.db.job_exists(job.id)? {
                        restore(app, job.reel_id)?;
                    }
                    let closed = app.db.complete_job(job.id)?;
                    finished = closed.existed;
                    if closed.notify {
                        filed = Some(false);
                    }
                }
                None => {
                    tracing::warn!(reel = job.reel_id, %error, "giving up");
                    let closed = app.db.fail_job(job.id, &error, None)?;
                    finished = closed.existed;
                    if closed.notify {
                        notify = before.map(|r| (r.sender_id.clone(), replies::gave_up(r)));
                    }
                }
            }
        }
    }

    match app.db.get_reel(job.reel_id)? {
        // Deleted while we were working: take what we wrote with it.
        None => {
            files::remove_reel_files(&app.config.data_dir, job.reel_id);
            notify = None;
        }
        Some(reel) => {
            if let Some(caption_only) = filed
                && reel.status == ReelStatus::Ready
            {
                // Others may still be waiting: several can be shared at once.
                let stats = app.db.library(&reel.sender_id).stats()?;
                let first = stats.total - stats.pending - stats.failed == 1;
                notify = Some((
                    reel.sender_id.clone(),
                    replies::processed(&reel, caption_only, first),
                ));
            }
            // A reel with a lasting link is sent back as that link, and can be
            // fetched again.
            let linked = reel.source_url.as_deref().and_then(links::lasting);
            if finished && (!app.config.keep_videos || linked.is_some()) {
                drop_video(app, &reel)?;
            }
        }
    }

    // Sent last: a reply that fails must not affect the job.
    if let Some((to, text)) = notify.filter(|(to, _)| app.allows(to).unwrap_or(false)) {
        outgoing::send_text(app, &to, &text).await;
    }
    Ok(())
}

/// Requeueing marks a reel pending; saving what it has marks it ready again.
fn restore(app: &App, reel_id: i64) -> anyhow::Result<()> {
    if let Some(reel) = app.db.get_reel(reel_id)?
        && reel.status != ReelStatus::Ready
    {
        app.db
            .save_extraction(reel.id, &reel.transcript, &current_extraction(&reel))?;
    }
    Ok(())
}

fn drop_video(app: &App, reel: &Reel) -> anyhow::Result<()> {
    if let Some(video) = &reel.video_path {
        files::remove(&app.config.data_dir, video);
        files::remove(&app.config.data_dir, &files::send_rel(reel.id));
        app.db
            .set_media(reel.id, None, reel.thumbnail_path.as_deref())?;
    }
    Ok(())
}

/// Whether the reel is still as this attempt found it. A changed note means that
/// words were added or taken back, and a new job will redo the work.
fn same_reel(app: &App, reel: &Reel) -> Result<bool, StageError> {
    Ok(app
        .db
        .get_reel(reel.id)
        .map_err(db_error)?
        .is_some_and(|now| {
            now.sender_id == reel.sender_id
                && now.message_id == reel.message_id
                && now.source_url == reel.source_url
                && now.note == reel.note
                && now.created_at == reel.created_at
        }))
}

async fn download(app: &App, reel: &Reel, url: &str) -> Result<Option<String>, StageError> {
    let data = &app.config.data_dir;
    let part_rel = files::part_rel(reel.id);
    files::remove(data, &part_rel);
    let part = data.join(&part_rel);
    let got = match app.services.fetcher.fetch(url, &part).await {
        Ok(got) => got,
        Err(e) => {
            files::remove(data, &part_rel);
            return Err(e);
        }
    };
    if !same_reel(app, reel)? {
        files::remove(data, &part_rel);
        return Ok(None);
    }
    let ext = match got.media_type {
        MediaType::Video => "mp4",
        MediaType::Image => "jpg",
    };
    let rel = files::media_rel(reel.id, ext);
    files::remove(data, &files::send_rel(reel.id));
    tokio::fs::rename(&part, data.join(&rel))
        .await
        .map_err(StageError::transient)?;
    if !app
        .db
        .set_media(reel.id, Some(&rel), reel.thumbnail_path.as_deref())
        .map_err(db_error)?
    {
        files::remove(data, &rel);
        return Ok(None);
    }
    Ok(Some(rel))
}

fn frame_count(duration_secs: f64) -> u32 {
    (duration_secs / SECS_PER_FRAME)
        .ceil()
        .clamp(MIN_FRAMES, MAX_FRAMES) as u32
}

#[derive(Default)]
struct Media {
    pictures: Vec<Vec<u8>>,
    /// One frame on its own.
    thumbnail: Option<Vec<u8>>,
    /// Ogg Opus.
    speech: Option<Vec<u8>>,
}

async fn take_apart(app: &App, video: &Path) -> Result<Media, StageError> {
    let info = media::probe(video).await?;
    let frames = |count, per_picture| {
        media::extract_frames(video, &info, count, per_picture, FRAME_MAX_SIDE)
    };
    let sound = async {
        match media::extract_speech(video, &info).await {
            Err(e) if !e.is_transient() => {
                tracing::warn!(error = %app.redact(e), "continuing without the sound");
                Ok(None)
            }
            found => found,
        }
    };
    let (pictures, thumbnail, speech) = tokio::try_join!(
        frames(frame_count(info.duration_secs), FRAMES_PER_PICTURE),
        frames(1, 1),
        sound
    )?;
    Ok(Media {
        pictures,
        thumbnail: thumbnail.into_iter().next(),
        speech,
    })
}

async fn write_thumbnail(app: &App, id: i64, frame: &[u8]) -> Option<String> {
    let rel = files::thumb_rel(id);
    match tokio::fs::write(app.config.data_dir.join(&rel), frame).await {
        Ok(()) => Some(rel),
        Err(e) => {
            tracing::warn!(reel = id, error = %e, "could not write a thumbnail");
            None
        }
    }
}

fn bare_extraction(reel: &Reel) -> Extraction {
    let text = [&reel.note, &reel.caption]
        .into_iter()
        .find(|t| !t.trim().is_empty());
    Extraction {
        category: Category::Missed,
        title: String::new(),
        summary: text.map_or_else(|| "Saved link".to_string(), |t| one_line(t, 200)),
        tags: Vec::new(),
        keywords: Vec::new(),
        places: Vec::new(),
    }
}

fn current_extraction(reel: &Reel) -> Extraction {
    Extraction {
        category: reel.category,
        title: reel.title.clone(),
        summary: reel.summary.clone(),
        tags: reel.tags.clone(),
        keywords: reel.keywords.clone(),
        places: reel
            .places
            .iter()
            .map(|p| ExtractedPlace {
                name: p.name.clone(),
                city: p.city.clone(),
                country: p.country.clone(),
            })
            .collect(),
    }
}

/// A folder the model made is also found by its name. There are only so many: with too
/// many of them nobody finds anything.
fn in_a_folder(mut extraction: Extraction, folders: &[Category]) -> Extraction {
    if let Category::Own(name) = extraction.category {
        if folders.contains(&extraction.category) || folders.len() < MAX_OWN {
            extraction.keywords.push(name.to_string());
        } else {
            extraction.category = Category::Other;
        }
    }
    extraction
}

/// The video is gone this time, so what was seen in it before still counts.
fn keep_what_was_seen(mut new: Extraction, reel: &Reel) -> Extraction {
    let old = current_extraction(reel);
    if new.category == Category::Missed {
        new.category = old.category;
        new.title = old.title;
        new.summary = old.summary;
    }
    new.tags.extend(old.tags);
    new.keywords.extend(old.keywords);
    new.places.extend(old.places);
    new
}

/// Looks up what is behind a pasted link, and adds the caption to a reel that has
/// none.
async fn open_link(app: &App, reel: &mut Reel, link: &str) -> Result<Opened, StageError> {
    let Some(opener) = &app.services.opener else {
        return Ok(Opened::default());
    };
    let mut opened = opener.open(link).await?;
    if reel.caption.trim().is_empty() && !opened.caption.trim().is_empty() {
        app.db
            .set_caption(reel.id, &opened.caption)
            .map_err(db_error)?;
        reel.caption = std::mem::take(&mut opened.caption);
    }
    Ok(opened)
}

/// The other pictures of a post, made small. One that fails is left out.
async fn fetch_pictures(app: &App, id: i64, urls: &[String]) -> Vec<Vec<u8>> {
    let rel = files::part_rel(id);
    let part = app.config.data_dir.join(&rel);
    let mut pictures = Vec::new();
    for url in urls {
        if !links::is_fetchable(url, &app.config.media_hosts) {
            continue;
        }
        let picture = async {
            app.services.fetcher.fetch(url, &part).await?;
            let info = media::probe(&part).await?;
            media::extract_frames(&part, &info, 1, 1, FRAME_MAX_SIDE).await
        };
        match picture.await {
            Ok(found) => pictures.extend(found),
            Err(e) => {
                tracing::warn!(reel = id, error = %app.redact(e), "leaving out a picture of a post");
            }
        }
        files::remove(&app.config.data_dir, &rel);
    }
    pictures
}

fn save(
    app: &App,
    reel: &Reel,
    transcript: &str,
    extraction: &Extraction,
) -> Result<bool, StageError> {
    if !same_reel(app, reel)? {
        return Ok(false);
    }
    let saved = app
        .db
        .save_extraction(reel.id, transcript, extraction)
        .map_err(db_error)?;
    if saved && !extraction.places.is_empty() {
        app.places.notify_one();
    }
    Ok(saved)
}

/// One attempt at a job. An error is returned to be retried, or when nothing at all
/// can be made of the reel. `last` turns retryable failures into fallbacks.
async fn attempt(app: &App, job: Job, home: usize, last: bool) -> Result<Done, StageError> {
    let Some(mut reel) = app.db.get_reel(job.reel_id).map_err(db_error)? else {
        return Ok(Done::Gone);
    };
    let data: &PathBuf = &app.config.data_dir;

    let mut problem = None;
    let mut video = reel
        .video_path
        .clone()
        .filter(|rel| files::resolve(data, rel).is_some());
    let mut media = reel.source_url.clone();
    let mut others = Vec::new();
    // A link to a page leads to the media; anything else is meant to be it.
    if let Some(link) = media.take_if(|u| links::lasting(u).is_some())
        && video.is_none()
        && links::instagram_link(&link).is_some()
    {
        match open_link(app, &mut reel, &link).await {
            Ok(found) => (media, others) = (found.media_url, found.others),
            Err(e) if e.worth_waiting(last) => return Err(e),
            Err(e) => problem = Some(e),
        }
    }
    if let (None, Some(url)) = (&video, media.as_deref()) {
        if links::is_fetchable(url, &app.config.media_hosts) {
            match download(app, &reel, url).await {
                Ok(Some(rel)) => video = Some(rel),
                Ok(None) => return Ok(Done::Gone),
                Err(e) if e.worth_waiting(last) => return Err(e),
                Err(e) => problem = Some(e),
            }
        } else {
            // The host only: the rest of the URL carries its signature.
            let host = url::Url::parse(url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_string));
            tracing::warn!(
                reel = reel.id,
                ?host,
                "not downloading the media: is the host missing from MEDIA_HOSTS?"
            );
            problem = Some(StageError::permanent(anyhow!(
                "the media is not on an allowed host"
            )));
        }
    }

    let mut frames = Vec::new();
    let mut speech = None;
    let mut thumbnail = None;
    if let Some(rel) = &video {
        match take_apart(app, &data.join(rel)).await {
            Ok(found) => {
                (frames, speech) = (found.pictures, found.speech);
                if let Some(frame) = &found.thumbnail {
                    thumbnail = write_thumbnail(app, reel.id, frame).await;
                }
                if thumbnail.is_some()
                    && !app
                        .db
                        .set_media(reel.id, Some(rel), thumbnail.as_deref())
                        .map_err(db_error)?
                {
                    return Ok(Done::Gone);
                }
            }
            Err(e) if e.worth_waiting(last) => return Err(e),
            Err(e) => problem = Some(e),
        }
    }
    if !others.is_empty() {
        // A long video in the same post must not leave them out.
        let half = MAX_PICTURES / 2;
        frames.truncate(MAX_PICTURES.saturating_sub(others.len()).max(half));
        let pictures = fetch_pictures(app, reel.id, &others).await;
        if !pictures.is_empty() {
            // It was looked at after all.
            problem = None;
        }
        frames.extend(pictures);
    }
    // The video may be gone by the time a reel is processed again (new words, or
    // words taken back). The stored thumbnail still shows what it was.
    if frames.is_empty()
        && thumbnail.is_none()
        && let Some(rel) = &reel.thumbnail_path
        && let Ok(image) = tokio::fs::read(data.join(rel)).await
    {
        frames.push(image);
    }

    let nothing = frames.is_empty()
        && speech.is_none()
        && [&reel.caption, &reel.note, &reel.transcript]
            .iter()
            .all(|t| t.trim().is_empty());
    if nothing {
        if let Some(e) = problem {
            return Err(e);
        }
        // A pasted link with no words is complete as it is; anything else failed.
        let is_link = reel
            .source_url
            .as_deref()
            .is_some_and(|u| links::lasting(u).is_some());
        if !is_link {
            return Err(StageError::permanent(anyhow!(
                "there is no video or text to analyse"
            )));
        }
        save(app, &reel, &reel.transcript, &bare_extraction(&reel))?;
        return Ok(Done::LinkOnly);
    }

    if let Some(e) = &problem {
        tracing::warn!(reel = reel.id, error = %app.redact(e), "could not read the media; using the text");
    }
    let folders = app.db.library(&reel.sender_id).own_folders();
    let folders = folders.map_err(db_error)?;
    let input = ExtractionInput {
        caption: &reel.caption,
        note: &reel.note,
        transcript: &reel.transcript,
        frames: &frames,
        folders: &folders,
    };
    let mut heard = String::new();
    let watched = routes::watch(
        &app.services.routes,
        home,
        input,
        speech.as_deref(),
        &mut heard,
        last,
        |e| app.redact(e),
    )
    .await;
    // What was heard before still counts when there is no sound this time.
    let transcript = if heard.is_empty() {
        reel.transcript.clone()
    } else {
        heard
    };
    let caption_only = problem.is_some() || frames.is_empty();
    let file = |extraction: Extraction, caption_only| -> Result<Done, StageError> {
        let extraction = in_a_folder(extraction, &folders);
        let extraction = if video.is_none() && has_extraction(&reel) {
            keep_what_was_seen(extraction, &reel)
        } else {
            extraction
        };
        Ok(if save(app, &reel, &transcript, &extraction)? {
            Done::Filed { caption_only }
        } else {
            Done::Gone
        })
    };
    let error = match watched {
        Ok(extraction) => return file(extraction, caption_only),
        Err(e) if e.worth_waiting(last) => return Err(e),
        Err(e) => e,
    };
    // Reprocessing: what is there already is better than what rules would give.
    if has_extraction(&reel) {
        if reel.status != ReelStatus::Ready {
            save(app, &reel, &transcript, &current_extraction(&reel))?;
        }
        return Err(error);
    }
    tracing::warn!(reel = reel.id, error = %app.redact(&error), "extraction failed; using keyword rules");
    // The rules cannot look at pictures.
    let input = ExtractionInput {
        transcript: &transcript,
        ..input
    };
    match app.services.fallback.extract(input).await {
        Ok(extraction) => file(extraction, true),
        Err(_) => {
            // Keep the transcript and a summary even though the job has failed.
            save(app, &reel, &transcript, &bare_extraction(&reel))?;
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backs_off_then_gives_up() {
        let delays: Vec<_> = (1..=MAX_ATTEMPTS).map(retry_delay).collect();
        assert_eq!(delays, [Some(60), Some(300), Some(1800), Some(7200), None]);
    }

    #[test]
    fn longer_reels_get_more_frames() {
        let counts = [0.0, 7.0, 21.0, 28.0, 104.0, f64::INFINITY].map(frame_count);
        assert_eq!(counts, [8, 8, 14, 19, 40, 40]);
    }

    #[test]
    fn a_job_cannot_outlive_its_lease() {
        assert!((JOB_TIMEOUT + SHUTDOWN_GRACE).as_secs() < LEASE_SECS as u64);
    }
}
