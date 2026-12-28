use std::{
    io::{IsTerminal, Read},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use sha2::{Digest, Sha256};
use tokio::{sync::watch, task::JoinSet};
use tracing_subscriber::EnvFilter;

use reel_bot::{
    app::{
        self, App, Services,
        background::{self, TokenRefresher},
        files, inbox, links, replies, server, text, web, worker,
    },
    config::{Config, LlmProvider},
    db::{Db, InsertOutcome, Job, Taken},
    download::Downloader,
    extract::build_extractor,
    geocode::{Geocoder, Nominatim},
    instagram::{Inbox, InstagramClient, Messenger},
    media, open,
    routes::build_routes,
    search::SearchQuery,
    transcribe::build_transcriber,
    types::{Category, NewReel, ReelStatus, now, truncate},
    zernio::Zernio,
};

const DB_FILE: &str = "reel-bot.db";
/// Longer than the worker's own grace for its current job.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Parser)]
#[command(version, about = "Search the Instagram reels you send to your bot")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the webhook server and worker (the default).
    Serve,
    /// Index a local video or an Instagram link; no Instagram account needed.
    Add {
        #[arg(value_name = "FILE_OR_LINK")]
        file: PathBuf,
        #[arg(long)]
        caption: Option<String>,
        #[arg(long)]
        note: Option<String>,
    },
    /// Search saved reels.
    Search {
        #[arg(required = true)]
        query: Vec<String>,
    },
    /// List saved reels, newest first.
    List {
        #[arg(long)]
        category: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    /// Show everything stored about one reel.
    Show { id: i64 },
    /// Delete a reel and its files.
    Delete { id: i64 },
    /// Run a stored reel through processing again.
    Reprocess { id: i64 },
    /// Have messages to the Instagram account delivered to this server.
    Subscribe,
    /// List the people on the waitlist, or take one off.
    Waitlist {
        /// The email or handle to remove.
        #[arg(long)]
        remove: Option<String>,
    },
    /// List the people who joined, and how much each keeps.
    People,
    /// Print the id of the connected Instagram account.
    Whoami,
    /// Check configuration and tools.
    Doctor,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    // Before the runtime starts: this changes the process environment.
    if let Err(e) = load_env_file() {
        eprintln!("error: {e:#}");
        return ExitCode::FAILURE;
    }
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();

    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("could not start the async runtime")
        .and_then(|runtime| runtime.block_on(run(cli.command.unwrap_or(Command::Serve))));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {}", text::redact_queries(&format!("{e:#}")));
            ExitCode::FAILURE
        }
    }
}

fn load_env_file() -> anyhow::Result<()> {
    match dotenvy::from_path(".env") {
        Ok(()) => Ok(()),
        Err(e) if e.not_found() => Ok(()),
        // The parser's own message quotes the line, which may hold a secret.
        Err(dotenvy::Error::LineParse(_, column)) => {
            bail!(
                "a line in .env could not be parsed (near column {column}); quote values that contain spaces"
            )
        }
        Err(_) => bail!("could not read .env"),
    }
}

async fn run(command: Command) -> anyhow::Result<()> {
    if matches!(command, Command::Doctor) {
        return doctor().await;
    }
    let config = Config::from_env()?;
    match command {
        Command::Serve => serve(config).await,
        Command::Add {
            file,
            caption,
            note,
        } => add(config, &file, caption, note).await,
        Command::Search { query } => {
            let db = open_store(&config)?;
            let query = query.join(" ");
            let found = db.search(
                &SearchQuery {
                    text: &query,
                    category: None,
                },
                20,
            )?;
            print_reels(&found);
            Ok(())
        }
        Command::List { category, limit } => {
            let db = open_store(&config)?;
            let found = match category {
                None => db.recent(limit, 0)?,
                Some(name) => {
                    let category = Category::parse(&name).context("unknown category")?;
                    db.by_category(category, limit)?
                }
            };
            print_reels(&found);
            Ok(())
        }
        Command::Show { id } => {
            let reel = open_store(&config)?.get_reel(id)?.context("no such reel")?;
            println!("{}", serde_json::to_string_pretty(&reel)?);
            Ok(())
        }
        Command::Delete { id } => {
            let deleted = open_store(&config)?.delete_reel(id)?;
            if deleted.count == 0 {
                bail!("no such reel");
            }
            files::remove_deleted(&config.data_dir, &deleted);
            println!("deleted #{id}");
            Ok(())
        }
        Command::Waitlist { remove } => {
            let db = open_store(&config)?;
            let Some(raw) = remove else {
                for contact in db.waitlist()? {
                    println!("{contact}");
                }
                return Ok(());
            };
            let Some(contact) = web::contact(&raw) else {
                bail!("not an email or a handle");
            };
            if !db.leave_waitlist(&contact)? {
                bail!("not on the list");
            }
            println!("removed");
            Ok(())
        }
        Command::Reprocess { id } => {
            let db = open_store(&config)?;
            let client = instagram_client(&config, &db)?;
            let app = build_app(config, db, client)?;
            run_reel(&app, id).await
        }
        Command::People => {
            let people = open_store(&config)?.people()?;
            println!("{} of {} places taken", people.len(), config.max_people);
            for (sender, joined, reels) in people {
                let days = (now() - joined) / 86_400;
                println!("{sender}  {reels} reels, joined {days} days ago");
            }
            Ok(())
        }
        Command::Subscribe if config.zernio.is_some() => {
            let zernio = zernio_client(&config)?.context("Zernio is not configured")?;
            let base = config
                .public_base_url
                .as_deref()
                .context("set PUBLIC_BASE_URL first: messages are delivered to it")?;
            zernio.subscribe(base).await?;
            println!("messages will be delivered to {base}/webhook/zernio");
            Ok(())
        }
        Command::Whoami if config.zernio.is_some() => {
            let zernio = zernio_client(&config)?.context("Zernio is not configured")?;
            let accounts = zernio.accounts().await?;
            if accounts.is_empty() {
                bail!("no Instagram account is connected at Zernio yet");
            }
            for (id, name) in accounts {
                println!("@{name}: ZERNIO_ACCOUNT_ID={id}");
            }
            Ok(())
        }
        Command::Subscribe => {
            let db = open_store(&config)?;
            let client = instagram_client(&config, &db)?.context("Instagram is not configured")?;
            client.subscribe().await?;
            println!("subscribed to message webhooks");
            Ok(())
        }
        Command::Whoami => {
            let db = open_store(&config)?;
            let client = instagram_client(&config, &db)?.context("Instagram is not configured")?;
            let id = client.account_id().await?;
            println!("account id: {id}");
            if config
                .instagram
                .as_ref()
                .and_then(|i| i.account_id.as_deref())
                != Some(id.as_str())
            {
                println!("set IG_ACCOUNT_ID={id} in .env");
            }
            Ok(())
        }
        // Handled above, before the configuration is loaded.
        Command::Doctor => Ok(()),
    }
}

fn print_reels(reels: &[reel_bot::types::Reel]) {
    if reels.is_empty() {
        println!("nothing found");
    }
    for reel in reels {
        println!("{}\n", replies::entry(reel, now()));
    }
}

fn open_store(config: &Config) -> anyhow::Result<Db> {
    files::prepare_data_dir(&config.data_dir).with_context(|| {
        format!(
            "could not prepare the data directory {}",
            config.data_dir.display()
        )
    })?;
    Db::open(&config.data_dir.join(DB_FILE))
}

fn zernio_client(config: &Config) -> anyhow::Result<Option<Arc<Zernio>>> {
    config
        .zernio
        .as_ref()
        .map(|z| Zernio::new(z).map(Arc::new))
        .transpose()
}

fn instagram_client(config: &Config, db: &Db) -> anyhow::Result<Option<Arc<InstagramClient>>> {
    let Some(instagram) = &config.instagram else {
        return Ok(None);
    };
    let token = background::startup_token(db, &instagram.access_token, now())?;
    Ok(Some(Arc::new(InstagramClient::new(
        &instagram.api_base,
        token,
    )?)))
}

/// Everything that is built from settings alone. `serve`, the commands that
/// process reels and `doctor` all go through here, so they accept the same ones.
fn build_services(
    config: &Config,
    client: Option<Arc<InstagramClient>>,
) -> anyhow::Result<Services> {
    let zernio = zernio_client(config)?;
    Ok(Services {
        messenger: client
            .map(|c| c as Arc<dyn Messenger>)
            .or(zernio.clone().map(|z| z as Arc<dyn Messenger>)),
        zernio,
        fetcher: Arc::new(Downloader::new(
            &config.media_hosts,
            config.max_video_bytes,
        )?),
        opener: config
            .open_links
            .then(|| Arc::new(open::YtDlp) as Arc<dyn open::LinkOpener>),
        routes: build_routes(config)?,
        fallback: build_extractor(&LlmProvider::Heuristic, config)?,
    })
}

fn build_geocoder(config: &Config) -> anyhow::Result<Option<Arc<dyn Geocoder>>> {
    if !config.geocoder {
        return Ok(None);
    }
    Ok(Some(Arc::new(Nominatim::new(&config.geocoder_base_url)?)))
}

fn build_app(
    config: Config,
    db: Db,
    client: Option<Arc<InstagramClient>>,
) -> anyhow::Result<Arc<App>> {
    let services = build_services(&config, client)?;
    Ok(App::new(config, db, services))
}

fn shutdown_signal() -> anyhow::Result<watch::Receiver<bool>> {
    let (stop, stopped) = watch::channel(false);
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::spawn(async move {
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = terminate.recv() => {}
            }
            tracing::info!("shutting down; signal again to stop at once");
            let _ = stop.send(true);
            // Once a handler is installed the default action is gone, so a
            // second signal has to be honoured here.
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = terminate.recv() => {}
            }
            std::process::exit(130);
        });
    }
    #[cfg(not(unix))]
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = stop.send(true);
        let _ = tokio::signal::ctrl_c().await;
        std::process::exit(130);
    });
    Ok(stopped)
}

fn warn_about_gaps(config: &Config) {
    match &config.zernio {
        Some(z) if z.account_id.is_none() => tracing::warn!(
            "ZERNIO_ACCOUNT_ID IS NOT SET: nobody is answered. Run whoami to see the id."
        ),
        None if config.instagram.is_none() => tracing::warn!(
            "INSTAGRAM IS NOT CONNECTED: no messages in or out. Set ZERNIO_API_KEY and ZERNIO_ACCOUNT_ID, or IG_ACCESS_TOKEN of your own Meta app."
        ),
        _ => {}
    }
    if config.providers == [LlmProvider::Heuristic] {
        tracing::warn!(
            "NO MODEL IS SET: videos are not looked at, reels are filed by their words only. Set GEMINI_API_KEY, or WORKERS_AI_ACCOUNT and WORKERS_AI_TOKEN (both free)."
        );
    }
    if config.allowed_senders.is_empty() && !config.open_signup {
        tracing::warn!(
            "ALLOWED_SENDER_IDS IS EMPTY: every message is ignored. Message the bot, then add the sender id this log prints, or set OPEN_SIGNUP=true."
        );
    }
    if config.public_base_url.is_none() {
        tracing::info!("PUBLIC_BASE_URL is not set, so stored videos cannot be sent back");
    }
    if !config.bind_addr.ip().is_loopback() {
        tracing::warn!(address = %config.bind_addr, "listening beyond this machine; put an HTTPS proxy in front");
    }
}

/// Where to ask for messages, when they cannot be delivered to this server.
fn asked_inbox(app: &App, client: Option<&Arc<InstagramClient>>) -> Option<Arc<dyn Inbox>> {
    let public = app.config.public_base_url.is_some();
    let instagram = app.config.instagram.as_ref();
    if let Some(client) = client {
        let delivered = public && instagram.is_some_and(|i| i.webhook.is_some());
        return (!delivered).then(|| Arc::clone(client) as Arc<dyn Inbox>);
    }
    let zernio = app.services.zernio.as_ref()?;
    (!public).then(|| Arc::clone(zernio) as Arc<dyn Inbox>)
}

async fn serve(config: Config) -> anyhow::Result<()> {
    media::check_tools()
        .await
        .context("ffmpeg and ffprobe are required")?;
    if config.open_links && !open::available().await {
        tracing::warn!("yt-dlp does not run here, so pasted links cannot be opened");
    }
    let db = open_store(&config)?;
    // Bound first: if another instance holds the port, its leases stay its own.
    let listener = tokio::net::TcpListener::bind(config.bind_addr)
        .await
        .with_context(|| format!("could not listen on {}", config.bind_addr))?;
    db.release_jobs()?;
    files::sweep_partials(&config.data_dir);
    files::sweep_temp(&config.data_dir, |owner| db.owner_alive(owner));
    let stopped = shutdown_signal()?;
    let client = instagram_client(&config, &db)?;
    warn_about_gaps(&config);
    let geocoder = build_geocoder(&config)?;
    let app = build_app(config, db, client.clone())?;

    let mut tasks = JoinSet::new();
    // One worker for each model, so that all of them are kept busy.
    for home in 0..app.services.routes.len() {
        tasks.spawn(worker::run(Arc::clone(&app), home, stopped.clone()));
    }
    if let Some(inbox) = asked_inbox(&app, client.as_ref()) {
        tasks.spawn(inbox::run(Arc::clone(&app), inbox, stopped.clone()));
    }
    tasks.spawn(background::purge_loop(Arc::clone(&app), stopped.clone()));
    if let Some(client) = client {
        let refresher: Arc<dyn TokenRefresher> = client;
        tasks.spawn(background::token_loop(
            Arc::clone(&app),
            refresher,
            stopped.clone(),
        ));
    }
    if let Some(geocoder) = geocoder {
        tasks.spawn(background::geocode_loop(
            Arc::clone(&app),
            geocoder,
            stopped.clone(),
        ));
    }

    tracing::info!(address = %app.config.bind_addr, "listening");
    let mut until = stopped.clone();
    server::serve(Arc::clone(&app), listener, async move {
        app::stopped(&mut until).await;
    })
    .await;

    let finish = async {
        while tasks.join_next().await.is_some() {}
        app.flush_deliveries().await;
    };
    if tokio::time::timeout(STOP_TIMEOUT, finish).await.is_err() {
        tracing::warn!("stopped with work unfinished; it resumes at next start");
    }
    Ok(())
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

async fn add(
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

/// Processes one stored reel here, leaving the rest of the queue alone.
async fn run_reel(app: &Arc<App>, id: i64) -> anyhow::Result<()> {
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

fn report(ok: bool, what: &str, detail: impl std::fmt::Display) -> bool {
    println!(
        "{} {what}: {detail}",
        if ok { "ok     " } else { "MISSING" }
    );
    ok
}

/// Says what is missing without ever printing a secret.
async fn doctor() -> anyhow::Result<()> {
    let config = match Config::from_env() {
        Ok(config) => config,
        Err(e) => bail!("configuration: {e:#}"),
    };
    let mut broken = false;

    match open_store(&config).and_then(|_| Ok(tempfile::tempfile_in(&config.data_dir)?)) {
        Ok(_) => {
            report(true, "data directory", config.data_dir.display());
        }
        Err(e) => broken |= !report(false, "data directory", format!("{e:#}")),
    }
    match media::check_tools().await {
        Ok(()) => {
            report(true, "ffmpeg", "ffmpeg and ffprobe run");
        }
        Err(e) => broken |= !report(false, "ffmpeg", format!("{e:#}")),
    }
    match (config.whisper_model.as_deref(), &config.workers_ai) {
        (None, None) if config.gemini.is_some() => {
            report(true, "ears", "Gemini listens as it looks");
        }
        (None, None) => {
            report(
                false,
                "ears",
                "no speech model: what is said in reels is not indexed",
            );
        }
        (None, Some(_)) => {
            report(true, "ears", "Whisper on Cloudflare Workers AI");
        }
        (Some(path), _) if !path.is_file() => {
            broken |= !report(
                false,
                "ears",
                format!(
                    "{} does not exist; see scripts/fetch-whisper-model.sh",
                    path.display()
                ),
            );
        }
        (Some(path), _) => match build_transcriber(&config) {
            Ok(_) => {
                report(true, "ears", path.display());
            }
            Err(e) => broken |= !report(false, "ears", format!("{e:#}")),
        },
    }
    // Built as `serve` would build them; nothing is contacted.
    let instagram = config
        .instagram
        .as_ref()
        .map(|i| InstagramClient::new(&i.api_base, i.access_token.clone()).map(Arc::new));
    let without_model = Config {
        // Loaded and reported above.
        whisper_model: None,
        ..config.clone()
    };
    let built = instagram
        .transpose()
        .and_then(|client| build_services(&without_model, client))
        .and_then(|_| build_geocoder(&config));
    if let Err(e) = built {
        broken |= !report(false, "settings", text::redact_queries(&format!("{e:#}")));
    }
    for provider in &config.providers {
        let model = match provider {
            LlmProvider::Heuristic => None,
            LlmProvider::Cloudflare => config.workers_ai.as_ref().map(|w| &w.model),
            LlmProvider::Gemini => config.gemini.as_ref().map(|g| &g.model),
            LlmProvider::Anthropic | LlmProvider::Local => Some(&config.llm_model),
        };
        match model {
            Some(model) => report(true, "eyes", format!("{}, {model}", provider.name())),
            None => report(
                false,
                "eyes",
                "no model: videos are not looked at. Set GEMINI_API_KEY, or WORKERS_AI_ACCOUNT and WORKERS_AI_TOKEN (both free)",
            ),
        };
    }
    if config.open_links {
        let runs = open::available().await;
        report(
            runs,
            "links",
            if runs {
                "pasted links are opened with yt-dlp"
            } else {
                "yt-dlp does not run here; install it or set OPEN_LINKS=false"
            },
        );
    }
    match &config.instagram {
        _ if config.zernio.is_some() => {
            let account = config.zernio.as_ref().and_then(|z| z.account_id.as_deref());
            report(
                account.is_some(),
                "instagram",
                account.map_or("ZERNIO_ACCOUNT_ID not set (run whoami)".into(), |id| {
                    format!("by way of Zernio, account {id}")
                }),
            );
        }
        Some(i) => {
            report(
                true,
                "instagram",
                if i.webhook.is_some() {
                    "your own Meta app: messages are delivered here"
                } else {
                    "your own Meta app: messages are asked for with its token"
                },
            );
            report(
                i.account_id.is_some(),
                "account id",
                i.account_id
                    .as_deref()
                    .unwrap_or("IG_ACCOUNT_ID not set (run whoami)"),
            );
        }
        None => {
            report(
                false,
                "instagram",
                "not connected: set ZERNIO_API_KEY (no Meta app needed), or IG_ACCESS_TOKEN",
            );
        }
    }
    report(
        config.open_signup || !config.allowed_senders.is_empty(),
        "people",
        if config.open_signup {
            format!(
                "open to the first {}, {} reels a day each",
                config.max_people, config.daily_limit
            )
        } else {
            format!("{} in ALLOWED_SENDER_IDS", config.allowed_senders.len())
        },
    );
    report(
        config.public_base_url.is_some(),
        "public URL",
        config
            .public_base_url
            .as_deref()
            .unwrap_or("PUBLIC_BASE_URL not set; videos cannot be sent back"),
    );
    report(
        config.api_token.is_some(),
        "API",
        if config.api_token.is_some() {
            "enabled"
        } else {
            "API_TOKEN not set; /api is off"
        },
    );
    report(true, "geocoder", if config.geocoder { "on" } else { "off" });

    if broken {
        bail!("something needs fixing before the server can work");
    }
    Ok(())
}
