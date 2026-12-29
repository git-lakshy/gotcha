//! Adds a local video or an Instagram link, and runs one reel through processing.

use std::{io::Read, path::Path, sync::Arc};

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};

use reel_watcher::{
    app::App,
    chat::replies,
    config::Config,
    db::{InsertOutcome, Job, Taken},
    instagram::links,
    saving::{files, worker},
    types::{NewReel, ReelStatus, now, truncate},
};

use super::setup::{build_app, instagram_client, open_store};

pub(super) async fn add(
    config: Config,
    file: &Path,
    caption: Option<String>,
    note: Option<String>,
) -> anyhow::Result<()> {
    if let Some(link) = file.to_str().and_then(links::instagram_link) {
        return add_link(config, link, caption, note).await;
    }
    let metadata =
        std::fs::metadata(file).with_context(|| format!("cannot read {}", file.display()))?;
    if !metadata.is_file() || metadata.len() == 0 {
        bail!("{} is not a video file", file.display());
    }
    if metadata.len() > config.max_video_bytes {
        bail!("the file is larger than MAX_VIDEO_MB");
    }
    let digest = file_digest(file)?;
    let digest = truncate(&digest, 32);

    let db = open_store(&config)?;
    let client = instagram_client(&config, &db)?;
    let app = build_app(config, db, client)?;
    let data = &app.config.data_dir;

    // Copied first, so that nothing is recorded if the file cannot be read.
    let staged = data.join(format!("media/import-{digest}.part"));
    std::fs::copy(file, &staged).context("could not copy the file into the data directory")?;
    // A new reel's job starts out ours, so that a running server cannot take it
    // before the file is recorded.
    let outcome = app.db.insert_reel_held(
        &NewReel {
            sender_id: "cli".to_string(),
            message_id: format!("cli-{digest}"),
            caption: caption.unwrap_or_default(),
            note: note.unwrap_or_default(),
            ..NewReel::default()
        },
        now(),
        worker::LEASE_SECS,
    );
    let attached = outcome.and_then(|(outcome, job)| attach(&app, file, &staged, outcome, job));
    // Gone already if it was moved into place.
    let _ = std::fs::remove_file(&staged);
    match attached? {
        Attached::Run(job) => {
            let id = job.reel_id;
            worker::run_job(&app, job, 0).await?;
            report_reel(&app, id)
        }
        Attached::Already(id) => {
            println!("already added as #{id}");
            Ok(())
        }
    }
}

async fn add_link(
    config: Config,
    link: String,
    caption: Option<String>,
    note: Option<String>,
) -> anyhow::Result<()> {
    let db = open_store(&config)?;
    let client = instagram_client(&config, &db)?;
    let app = build_app(config, db, client)?;
    let digest = hex::encode(Sha256::digest(&link));
    let reel = NewReel {
        sender_id: "cli".to_string(),
        message_id: format!("cli-{}", truncate(&digest, 32)),
        source_url: Some(link),
        caption: caption.unwrap_or_default(),
        note: note.unwrap_or_default(),
        ..NewReel::default()
    };
    match app.db.insert_reel_held(&reel, now(), worker::LEASE_SECS)? {
        (InsertOutcome::Inserted(id), Some(job)) => {
            worker::run_job(&app, job, 0).await?;
            report_reel(&app, id)
        }
        // Added before: one that failed, or has new words, is worth another go.
        (InsertOutcome::Updated(id), _) => run_reel(&app, id).await,
        (outcome, _) => {
            let id = outcome.id();
            match app.db.get_reel(id)?.map(|r| r.status) {
                Some(ReelStatus::Ready) => {
                    println!("already added as #{id}");
                    Ok(())
                }
                _ => run_reel(&app, id).await,
            }
        }
    }
}

enum Attached {
    Run(Job),
    Already(i64),
}

fn attach(
    app: &App,
    file: &Path,
    staged: &Path,
    outcome: InsertOutcome,
    job: Option<Job>,
) -> anyhow::Result<Attached> {
    let (InsertOutcome::Inserted(id)
    | InsertOutcome::Duplicate(id)
    | InsertOutcome::Updated(id)
    | InsertOutcome::NoteFull(id)) = outcome;
    let data = &app.config.data_dir;
    let job = match job {
        Some(job) => job,
        None => {
            let reel = app.db.get_reel(id)?.context("the reel was deleted")?;
            // An earlier `add` that stopped half way left a reel without its file.
            let has_file = reel
                .video_path
                .is_some_and(|rel| files::resolve(data, &rel).is_some());
            let dropped = reel.status == ReelStatus::Ready && reel.thumbnail_path.is_some();
            let complete = has_file || dropped;
            if complete && !matches!(outcome, InsertOutcome::Updated(_)) {
                return Ok(Attached::Already(id));
            }
            let job = match app.db.take_reel(id, now(), worker::LEASE_SECS)? {
                Taken::Job(job) => job,
                Taken::Busy => bail!("#{id} is being processed by another process; try again soon"),
                Taken::Missing => bail!("the reel was deleted"),
            };
            // New words only: the file it has is kept.
            if complete {
                return Ok(Attached::Run(job));
            }
            job
        }
    };
    let rel = files::media_rel(id, files::import_extension(file));
    std::fs::rename(staged, data.join(&rel))?;
    app.db.set_media(id, Some(&rel), None)?;
    Ok(Attached::Run(job))
}

/// Identifies a local file by its contents, so adding it twice is noticed.
fn file_digest(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            return Ok(hex::encode(hasher.finalize()));
        }
        hasher.update(chunk.get(..read).unwrap_or_default());
    }
}

/// Processes one stored reel here, leaving the rest of the queue alone.
pub(super) async fn run_reel(app: &Arc<App>, id: i64) -> anyhow::Result<()> {
    let job = match app.db.take_reel(id, now(), worker::LEASE_SECS)? {
        Taken::Job(job) => job,
        Taken::Busy => bail!("#{id} is being processed by another process; try again soon"),
        Taken::Missing => bail!("no such reel"),
    };
    worker::run_job(app, job, 0).await?;
    report_reel(app, id)
}

fn report_reel(app: &App, id: i64) -> anyhow::Result<()> {
    let reel = app.db.get_reel(id)?.context("the reel was deleted")?;
    println!("{}", replies::info(&reel, now()));
    match reel.status {
        ReelStatus::Ready => Ok(()),
        ReelStatus::Pending => {
            println!("not finished yet: it will be retried while the server runs");
            Ok(())
        }
        ReelStatus::Failed => bail!("#{id} could not be processed; see the log above"),
    }
}
