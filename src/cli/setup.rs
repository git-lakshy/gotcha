//! Builds the bot from its settings.

use std::sync::Arc;

use anyhow::Context;

use reel_bot::{
    app::{App, Services, background, files},
    config::{Config, LlmProvider},
    db::Db,
    download::Downloader,
    geocode::{Geocoder, Nominatim},
    instagram::{
        Messenger, Meta,
        public::{LinkOpener, PublicPages},
        zernio::Zernio,
    },
    models::{build_extractor, routes::build_routes},
    types::now,
    waitlist::Waitlist,
};

const DB_FILE: &str = "reel-bot.db";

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

pub(super) fn instagram_client(config: &Config, db: &Db) -> anyhow::Result<Option<Arc<Meta>>> {
    let Some(instagram) = &config.instagram else {
        return Ok(None);
    };
    let token = background::startup_token(db, &instagram.access_token, now())?;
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
        waitlist: config.waitlist.as_ref().map(Waitlist::new).transpose()?,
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

pub(super) fn build_geocoder(config: &Config) -> anyhow::Result<Option<Arc<dyn Geocoder>>> {
    if !config.geocoder {
        return Ok(None);
    }
    Ok(Some(Arc::new(Nominatim::new(&config.geocoder_base_url)?)))
}

pub(super) fn build_app(
    config: Config,
    db: Db,
    client: Option<Arc<Meta>>,
) -> anyhow::Result<Arc<App>> {
    let services = build_services(&config, client)?;
    Ok(App::new(config, db, services))
}
