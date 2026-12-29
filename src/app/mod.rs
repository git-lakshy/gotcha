mod answers;
pub mod api;
pub mod background;
pub mod commands;
pub mod export;
pub mod files;
pub mod inbox;
pub mod incoming;
pub mod links;
pub mod outgoing;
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
    config::Config,
    db::Db,
    download::Fetcher,
    instagram::{Messenger, public::LinkOpener, zernio::Zernio},
    models::{Extractor, routes::Route},
    waitlist::Waitlist,
};

pub const LIST_PAGE: u32 = 200;

const MAX_FOLLOWERS: usize = 10_000;

pub struct Services {
    /// Absent when Instagram is not configured; replies are then dropped.
    pub messenger: Option<Arc<dyn Messenger>>,
    /// Set when messages come by way of Zernio.
    pub zernio: Option<Arc<Zernio>>,
    pub waitlist: Option<Waitlist>,
    pub fetcher: Arc<dyn Fetcher>,
    /// Absent when links are not to be opened; they are then kept as links.
    pub opener: Option<Arc<dyn LinkOpener>>,
    /// One worker runs for each.
    pub routes: Vec<Route>,
    /// Keyword rules, used when every route has failed for good, so that an API
    /// outage or a bad key cannot leave a reel unfiled.
    pub fallback: Arc<dyn Extractor>,
}

pub struct App {
    pub config: Config,
    pub db: Db,
    pub services: Services,
    pub signer: Option<signing::MediaSigner>,
    /// Signs the links to the private web page. Absent without Instagram.
    pub sessions: Option<signing::SessionSigner>,
    pub work: Notify,
    pub places: Notify,
    /// Makes "was this message handled?" and handling it one step.
    events: Mutex<()>,
    strangers: Mutex<HashSet<String>>,
    /// People known to follow the account, so they are not asked to.
    followers: Mutex<HashSet<String>>,
    /// Reels a worker is on. One that is queued again meanwhile has a new job,
    /// which must wait until the old one is done.
    busy: Mutex<HashSet<i64>>,
    deliveries: Mutex<JoinSet<()>>,
    /// Video compression is heavy; one at a time also stops two requests
    /// writing the same cache file.
    compress: Semaphore,
}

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
    /// Whether this person may use the bot.
    fn allows(&self, person: &str) -> anyhow::Result<bool> {
        Ok(self.config.allows(person)
            || self.services.waitlist.is_some() && self.db.has_joined(person)?)
    }

    fn note_follower(&self, person: &str, follows: bool) {
        let mut followers = lock(&self.followers);
        if !follows {
            followers.remove(person);
            return;
        }
        if followers.len() >= MAX_FOLLOWERS {
            followers.clear();
        }
        followers.insert(person.to_string());
    }

    fn follows(&self, person: &str) -> bool {
        lock(&self.followers).contains(person)
    }

    pub fn new(config: Config, db: Db, services: Services) -> Arc<Self> {
        let secret = config.signing_secret().map(|s| s.expose().as_bytes());
        let signer = secret.map(signing::MediaSigner::new);
        let sessions = secret.map(signing::SessionSigner::new);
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
            followers: Mutex::new(HashSet::new()),
            busy: Mutex::new(HashSet::new()),
            deliveries: Mutex::new(JoinSet::new()),
            compress: Semaphore::new(1),
        })
    }

    pub fn spawn_delivery(self: &Arc<Self>, replies: Vec<outgoing::Outgoing>) {
        if replies.is_empty() {
            return;
        }
        let app = Arc::clone(self);
        let mut set = lock(&self.deliveries);
        while set.try_join_next().is_some() {}
        set.spawn(async move { outgoing::deliver(&app, replies).await });
    }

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
            .chain(c.llm_api_key.iter())
            .chain(c.workers_ai.iter().map(|w| &w.token))
            .chain(c.gemini.iter().map(|g| &g.api_key))
            .chain(c.zernio.iter().map(|z| &z.api_key))
            .chain(c.waitlist.iter().map(|w| &w.key))
        {
            let secret = secret.expose();
            if secret.len() >= 8 {
                out = out.replace(secret, "<redacted>");
            }
        }
        crate::types::truncate(&out, 1000).to_string()
    }
}
