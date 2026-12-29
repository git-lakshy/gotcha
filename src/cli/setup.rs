//! Builds the bot from its settings.

use std::sync::Arc;

use anyhow::{Context, bail};

use reel_watcher::{
    app::{App, Services},
    config::{Config, LlmProvider},
    db::Db,
    instagram::{
        Messenger, Meta,
        public::{LinkOpener, PublicPages},
        token,
        zernio::Zernio,
    },
    models::{build_extractor, routes::build_routes},
    saving::{download::Downloader, files},
    types::now,
};

const DB_FILE: &str = "reel-watcher.db";

pub(super) fn open_store(config: &Config) -> anyhow::Result<Db> {
    files::prepare_data_dir(&config.data_dir).with_context(|| {
        format!(
            "could not prepare the data directory {}",
            config.data_dir.display()
        )
    })?;
    Db::open(&config.data_dir.join(DB_FILE))
}

pub(super) fn zernio_client(config: &Config) -> anyhow::Result<Option<Arc<Zernio>>> {
    config
        .zernio
        .as_ref()
        .map(|z| Zernio::new(z).map(Arc::new))
        .transpose()
}

/// Fills in which Instagram account the bot speaks for, if that is not set.
pub(super) async fn find_account(config: &mut Config) -> anyhow::Result<()> {
    if config
        .zernio
        .as_ref()
        .is_none_or(|z| z.account_id.is_some())
    {
        return Ok(());
    }
    let zernio = zernio_client(config)?.context("Zernio is not configured")?;
    let accounts = zernio.accounts().await?;
    let [(id, name)] = accounts.as_slice() else {
        if accounts.is_empty() {
            bail!("no Instagram account is connected at Zernio yet");
        }
        let lines: Vec<String> = accounts
            .iter()
            .map(|(id, name)| format!("ZERNIO_ACCOUNT_ID={id} (@{name})"))
            .collect();
        bail!(
            "several Instagram accounts are connected at Zernio; put the bot's into .env: {}",
            lines.join(", ")
        );
    };
    tracing::info!("speaking for @{name}");
    if let Some(zernio) = &mut config.zernio {
        zernio.account_id = Some(id.clone());
    }
    Ok(())
}

pub(super) fn instagram_client(config: &Config, db: &Db) -> anyhow::Result<Option<Arc<Meta>>> {
    let Some(instagram) = &config.instagram else {
        return Ok(None);
    };
    let token = token::startup_token(db, &instagram.access_token, now())?;
    Ok(Some(Arc::new(Meta::new(&instagram.api_base, token)?)))
}

/// Everything that is built from settings alone. `serve`, the commands that
/// process reels and `doctor` all go through here, so they accept the same ones.
pub(super) fn build_services(
    config: &Config,
    client: Option<Arc<Meta>>,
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
            .then(|| PublicPages::new().map(|p| Arc::new(p) as Arc<dyn LinkOpener>))
            .transpose()?,
        routes: build_routes(config)?,
        fallback: build_extractor(&LlmProvider::Heuristic, config)?,
    })
}

pub(super) fn build_app(
    config: Config,
    db: Db,
    client: Option<Arc<Meta>>,
) -> anyhow::Result<Arc<App>> {
    let services = build_services(&config, client)?;
    Ok(App::new(config, db, services))
}
