//! Slow housekeeping: geocoding, raw event purge and the Instagram token.

use std::{collections::HashSet, sync::Arc, time::Duration};

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::{
    config::Secret,
    db::{Db, PendingPlace, text::place_query},
    error::StageError,
    geocode::Geocoder,
    instagram::{InstagramClient, client::RefreshedToken},
    types::now,
};

use super::{App, stopped};

pub const RAW_EVENT_RETENTION_SECS: i64 = 14 * 86_400;

const DAY: i64 = 86_400;
const KV_TOKEN: &str = "ig_token";
const KV_TOKEN_ENV: &str = "ig_token_env_sha256";
const KV_NEXT_REFRESH: &str = "ig_token_next_refresh";

#[async_trait]
pub trait TokenRefresher: Send + Sync {
    async fn refresh(&self) -> Result<RefreshedToken, StageError>;
    fn adopt(&self, token: Secret);
}

#[async_trait]
impl TokenRefresher for InstagramClient {
    async fn refresh(&self) -> Result<RefreshedToken, StageError> {
        self.refresh_token().await
    }
    fn adopt(&self, token: Secret) {
        self.set_token(token);
    }
}

fn token_hash(token: &Secret) -> String {
    hex::encode(Sha256::digest(token.expose().as_bytes()))
}

/// The token to start with. A refreshed one is kept in the database, but only
/// while `IG_ACCESS_TOKEN` is unchanged: a new token in `.env` wins.
pub fn startup_token(db: &Db, env: &Secret, now: i64) -> anyhow::Result<Secret> {
    let env_hash = token_hash(env);
    if db.kv_get(KV_TOKEN_ENV)?.as_deref() == Some(env_hash.as_str())
        && let Some(stored) = db.kv_get(KV_TOKEN)?.filter(|t| !t.is_empty())
    {
        return Ok(Secret::new(stored));
    }
    db.kv_set_many(&[
        (KV_TOKEN, env.expose()),
        // Instagram only refreshes tokens that are at least a day old.
        (KV_NEXT_REFRESH, &(now + DAY).to_string()),
        (KV_TOKEN_ENV, &env_hash),
    ])?;
    Ok(env.clone())
}

/// Seconds until the refresh after a successful one: weekly, sooner if the token
/// is short-lived, never within a day.
fn next_interval(expires_in_secs: u64) -> i64 {
    let week = 7 * DAY;
    match i64::try_from(expires_in_secs / 2) {
        Ok(0) | Err(_) => week,
        Ok(half) => half.clamp(DAY, week),
    }
}

/// Refreshes the token if it is time to.
pub async fn refresh_if_due(
    app: &App,
    client: &dyn TokenRefresher,
    now: i64,
) -> anyhow::Result<()> {
    let db = &app.db;
    // The stored record belongs to whichever `IG_ACCESS_TOKEN` was seen last. A
    // process started with an older one must leave it alone.
    let mine = app
        .config
        .instagram
        .as_ref()
        .map(|i| token_hash(&i.access_token))
        .unwrap_or_default();
    if db.kv_get(KV_TOKEN_ENV)?.as_deref() != Some(mine.as_str()) {
        return Ok(());
    }
    let due = db
        .kv_get(KV_NEXT_REFRESH)?
        .and_then(|v| v.parse::<i64>().ok());
    let Some(due) = due else {
        let next = (now + DAY).to_string();
        db.kv_set_guarded(KV_TOKEN_ENV, &mine, &[(KV_NEXT_REFRESH, &next)])?;
        return Ok(());
    };
    if now < due {
        return Ok(());
    }
    match client.refresh().await {
        Ok(token) => {
            let next = (now + next_interval(token.expires_in_secs)).to_string();
            // Checked again: `.env` may have been replaced during the request.
            db.kv_set_guarded(
                KV_TOKEN_ENV,
                &mine,
                &[
                    (KV_TOKEN, token.access_token.expose()),
                    (KV_NEXT_REFRESH, &next),
                ],
            )?;
            client.adopt(token.access_token);
            tracing::info!("refreshed the Instagram token");
        }
        Err(e) => {
            let next = (now + DAY / 4).to_string();
            db.kv_set_guarded(KV_TOKEN_ENV, &mine, &[(KV_NEXT_REFRESH, &next)])?;
            tracing::warn!(error = %app.redact(e), "could not refresh the Instagram token; trying again in 6 hours");
        }
    }
    Ok(())
}

pub async fn token_loop(
    app: Arc<App>,
    client: Arc<dyn TokenRefresher>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        if let Err(e) = refresh_if_due(&app, client.as_ref(), now()).await {
            tracing::error!(error = %app.redact(e), "token upkeep failed");
        }
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(3600)) => {}
            () = stopped(&mut shutdown) => break,
        }
    }
}

pub async fn purge_loop(app: Arc<App>, mut shutdown: watch::Receiver<bool>) {
    loop {
        if let Err(e) = app.db.purge_raw_events(now() - RAW_EVENT_RETENTION_SECS) {
            tracing::error!(error = %app.redact(e), "could not purge old webhook events");
        }
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(6 * 3600)) => {}
            () = stopped(&mut shutdown) => break,
        }
    }
}

fn query_for(place: &PendingPlace) -> Option<String> {
    place_query(&place.name, place.city.as_deref(), place.country.as_deref())
}

/// Looks up a batch of places. A transient failure ends the batch so the caller
/// can back off. Places the service rejects are left in `rejected`, to be tried
/// again after a restart rather than recorded as not found.
pub async fn geocode_pass(
    app: &App,
    geocoder: &dyn Geocoder,
    rejected: &mut HashSet<i64>,
) -> Result<usize, StageError> {
    let limit = u32::try_from(rejected.len().saturating_add(10)).unwrap_or(u32::MAX);
    let pending = app
        .db
        .places_to_geocode(limit)
        .map_err(StageError::Transient)?;
    let mut done = 0;
    for place in pending
        .iter()
        .filter(|p| !rejected.contains(&p.place_id))
        .collect::<Vec<_>>()
    {
        let location = match query_for(place) {
            None => None,
            Some(query) => {
                let key = query.to_lowercase();
                match app
                    .db
                    .geocode_cache_get(&key)
                    .map_err(StageError::Transient)?
                {
                    Some(cached) => cached,
                    None => match geocoder.geocode(&query).await {
                        Ok(found) => {
                            app.db
                                .geocode_cache_put_for(place.place_id, &key, found)
                                .map_err(StageError::Transient)?;
                            found
                        }
                        Err(e) if e.is_transient() => return Err(e),
                        Err(e) => {
                            tracing::warn!(error = %app.redact(e), "the geocoder rejected a place");
                            rejected.insert(place.place_id);
                            continue;
                        }
                    },
                }
            }
        };
        app.db
            .set_place_location(place.place_id, location)
            .map_err(StageError::Transient)?;
        done += 1;
    }
    Ok(done)
}

pub async fn geocode_loop(
    app: Arc<App>,
    geocoder: Arc<dyn Geocoder>,
    mut shutdown: watch::Receiver<bool>,
) {
    const IDLE: Duration = Duration::from_secs(60);
    const LONGEST: Duration = Duration::from_secs(3600);
    let mut rejected = HashSet::new();
    let mut backoff = IDLE;
    loop {
        let wait = tokio::select! {
            result = geocode_pass(&app, geocoder.as_ref(), &mut rejected) => match result {
                Ok(done) => {
                    backoff = IDLE;
                    // More may be waiting beyond this batch.
                    if done > 0 { continue; }
                    None
                }
                Err(e) => {
                    tracing::warn!(error = %app.redact(e), "geocoding paused");
                    let wait = backoff;
                    backoff = (backoff * 2).min(LONGEST);
                    Some(wait)
                }
            },
            () = stopped(&mut shutdown) => break,
        };
        tokio::select! {
            () = tokio::time::sleep(wait.unwrap_or(IDLE)) => {}
            // New places do not cut a backoff short.
            () = app.places.notified(), if wait.is_none() => {}
            () = stopped(&mut shutdown) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_interval_stays_sensible() {
        assert_eq!(next_interval(60 * DAY as u64), 7 * DAY);
        assert_eq!(next_interval(4 * DAY as u64), 2 * DAY);
        assert_eq!(next_interval(60), DAY);
        assert_eq!(next_interval(0), 7 * DAY);
        assert_eq!(next_interval(u64::MAX), 7 * DAY);
    }

    #[test]
    fn place_queries() {
        let place = PendingPlace {
            place_id: 1,
            name: "Jama\nMasjid".into(),
            city: Some("Delhi".into()),
            country: Some(" ".into()),
        };
        assert_eq!(query_for(&place).as_deref(), Some("Jama Masjid, Delhi"));
    }
}
