//! Webhook server, bot commands, worker, REST API and web pages.

pub mod api;
pub mod background;
pub mod bot;
pub mod commands;
pub mod export;
pub mod files;
pub mod links;
pub mod replies;
pub mod seen;
pub mod server;
pub mod signing;
pub mod text;
pub mod web;
pub mod worker;

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use tokio::{
    sync::{Notify, Semaphore, watch},
    task::JoinSet,
};

use crate::{
    config::Config, db::Db, download::Fetcher, extract::Extractor, instagram::Messenger,
    transcribe::Transcriber,
};

/// The most one database listing returns.
pub const LIST_PAGE: u32 = 200;

/// The outside world, behind traits so that tests can replace it.
pub struct Services {
    /// Absent when Instagram is not configured; replies are then dropped.
    pub messenger: Option<Arc<dyn Messenger>>,
    pub fetcher: Arc<dyn Fetcher>,
    pub extractor: Arc<dyn Extractor>,
    /// Keyword rules, used when `extractor` has failed for good, so that an API
    /// outage or a bad key cannot leave a reel unfiled.
    pub fallback: Arc<dyn Extractor>,
    pub transcriber: Arc<dyn Transcriber>,
}

/// Everything shared between the server, the worker and the background tasks.
pub struct App {
    pub config: Config,
    pub db: Db,
    pub services: Services,
    pub signer: Option<signing::MediaSigner>,
    /// Signs the links to the private web page. Absent without Instagram.
    pub sessions: Option<signing::SessionSigner>,
    /// Signalled when a job may be waiting.
    pub work: Notify,
    /// Signalled when places may need geocoding.
    pub places: Notify,
    /// Makes "was this message handled?" and handling it one step.
    events: Mutex<()>,
    strangers: Mutex<HashSet<String>>,
    deliveries: Mutex<JoinSet<()>>,
    /// Video compression is heavy; one at a time also stops two requests
    /// writing the same cache file.
    compress: Semaphore,
}

/// Resolves once shutdown has been asked for, or can no longer be.
pub async fn stopped(shutdown: &mut watch::Receiver<bool>) {
    // The borrowed value is dropped here: it must not be held across an await.
    let _ = shutdown.wait_for(|stop| *stop).await;
}

/// Runs database and file work off the async threads, which a slow disk would
/// otherwise hold up, webhooks included.
pub(crate) async fn blocking<T: Send + 'static>(
    app: &Arc<App>,
    work: impl FnOnce(&App) -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let app = Arc::clone(app);
    tokio::task::spawn_blocking(move || work(&app)).await?
}

/// Every mutex here guards data that stays valid if a holder panicked.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl App {
    pub fn new(config: Config, db: Db, services: Services) -> Arc<Self> {
        let signer = config
            .instagram
            .as_ref()
            .map(|ig| signing::MediaSigner::new(ig.app_secret.expose().as_bytes()));
        let sessions = config
            .instagram
            .as_ref()
            .map(|ig| signing::SessionSigner::new(ig.app_secret.expose().as_bytes()));
        Arc::new(Self {
            config,
            db,
            services,
            signer,
            sessions,
            work: Notify::new(),
            places: Notify::new(),
            events: Mutex::new(()),
            strangers: Mutex::new(HashSet::new()),
            deliveries: Mutex::new(JoinSet::new()),
            compress: Semaphore::new(1),
        })
    }

    /// Sends replies without making the caller wait.
    pub fn spawn_delivery(self: &Arc<Self>, replies: Vec<bot::Outgoing>) {
        if replies.is_empty() {
            return;
        }
        let app = Arc::clone(self);
        let mut set = lock(&self.deliveries);
        while set.try_join_next().is_some() {}
        set.spawn(async move { bot::deliver(&app, replies).await });
    }

    /// Waits for replies that are still being sent.
    pub async fn flush_deliveries(&self) {
        let mut set = std::mem::take(&mut *lock(&self.deliveries));
        while set.join_next().await.is_some() {}
    }

    /// Error text that is safe to log or store: no URL queries, no configured secrets.
    pub fn redact(&self, error: impl std::fmt::Display) -> String {
        let mut out = text::redact_queries(&error.to_string());
        let c = &self.config;
        let instagram = c
            .instagram
            .iter()
            .flat_map(|i| [&i.app_secret, &i.verify_token, &i.access_token]);
        for secret in instagram
            .chain(c.api_token.iter())
            .chain(c.anthropic_api_key.iter())
        {
            let secret = secret.expose();
            if secret.len() >= 8 {
                out = out.replace(secret, "<redacted>");
            }
        }
        crate::types::truncate(&out, 1000).to_string()
    }
}
