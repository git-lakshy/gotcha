//! Runs the server, the workers and the background tasks until told to stop.

use std::{sync::Arc, time::Duration};

use anyhow::Context;
use tokio::{sync::watch, task::JoinSet};

use reel_watcher::{
    app,
    config::{Config, LlmProvider},
    instagram::{
        inbox, public,
        token::{self, TokenRefresher},
    },
    saving::{files, media, worker},
    server,
};

use super::setup::{build_app, find_account, instagram_client, open_store};

/// Longer than the worker's own grace for its current job.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) async fn serve(mut config: Config) -> anyhow::Result<()> {
    media::check_tools()
        .await
        .context("ffmpeg and ffprobe are required")?;
    if config.open_links && !public::available().await {
        tracing::warn!("yt-dlp does not run here, so pasted links cannot be opened");
    }
    find_account(&mut config).await?;
    let db = open_store(&config)?;
    // Bound first: if another instance holds the port, its leases stay its own.
    let listener = tokio::net::TcpListener::bind(config.bind_addr)
        .await
        .with_context(|| format!("could not listen on {}", config.bind_addr))?;
    db.release_jobs()?;
    files::sweep_partials(&config.data_dir);
    let stopped = shutdown_signal()?;
    let client = instagram_client(&config, &db)?;
    warn_about_gaps(&config);
    let app = build_app(config, db, client.clone())?;

    let mut tasks = JoinSet::new();
    // One worker for each model, so that all of them are kept busy.
    for home in 0..app.services.routes.len() {
        tasks.spawn(worker::run(Arc::clone(&app), home, stopped.clone()));
    }
    // Without a public address nothing can be delivered here, so it is asked for.
    if let (Some(zernio), None) = (&app.services.zernio, &app.config.public_base_url) {
        tasks.spawn(inbox::run(
            Arc::clone(&app),
            Arc::clone(zernio),
            stopped.clone(),
        ));
    }
    if let Some(client) = client {
        let refresher: Arc<dyn TokenRefresher> = client;
        tasks.spawn(token::token_loop(
            Arc::clone(&app),
            refresher,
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
    if config.zernio.is_none() && config.instagram.is_none() {
        tracing::warn!(
            "INSTAGRAM IS NOT CONNECTED: no messages in or out. Set ZERNIO_API_KEY, or the IG_ settings of your own Meta app."
        );
    }
    if config.providers == [LlmProvider::Heuristic] {
        tracing::warn!(
            "NO MODEL IS SET: videos are not looked at, reels are filed by their words only. Set GEMINI_API_KEY, or WORKERS_AI_ACCOUNT and WORKERS_AI_TOKEN (both free)."
        );
    }
    if config.allowed_senders.is_empty() && config.max_people == 0 {
        tracing::warn!(
            "NOBODY IS LET IN: MAX_PEOPLE is 0 and ALLOWED_SENDER_IDS is empty, so every message is ignored."
        );
    }
    if config.public_base_url.is_none() {
        tracing::info!("PUBLIC_BASE_URL is not set, so stored videos cannot be sent back");
    }
    if !config.bind_addr.ip().is_loopback() {
        tracing::warn!(address = %config.bind_addr, "listening beyond this machine; put an HTTPS proxy in front");
    }
}
