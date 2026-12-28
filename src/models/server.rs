//! Model servers reached over HTTP: Cloudflare Workers AI, which is free up to a
//! daily allowance, or one you run yourself.

use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use serde_json::Value;

use crate::{config::Secret, error::StageError, types::now};

const MAX_REPLY_BYTES: usize = 1024 * 1024;
const DAY: i64 = 24 * 60 * 60;

pub enum Key {
    None,
    Bearer(Secret),
    Header(&'static str, Secret),
}

pub struct ModelServer {
    client: reqwest::Client,
    base: String,
    key: Key,
}

/// Reels may cross this machine or a container network unencrypted, nothing wider.
fn check(base: &str) -> anyhow::Result<()> {
    let url = url::Url::parse(base).context("the model server's address is not a URL")?;
    let near = match url.host() {
        Some(url::Host::Domain(host)) => !host.contains('.'),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if url.scheme() == "https" || (url.scheme() == "http" && near) {
        Ok(())
    } else {
        bail!("the model server must use https unless it runs on this machine")
    }
}

/// A minute after the next time it is `hour` o'clock UTC.
fn next(hour: i64, now: i64) -> i64 {
    let into_day = (now - hour * 60 * 60).rem_euclid(DAY);
    now - into_day + DAY + 60
}

/// When a refused request may be made again, if a day's allowance is what ran out.
fn new_allowance(body: &str, now: i64) -> Option<i64> {
    if body.contains("daily free allocation") {
        // Workers AI: midnight UTC.
        Some(next(0, now))
    } else if body.contains("PerDay") {
        // Gemini: midnight Pacific, which is this in winter and an hour sooner in summer.
        Some(next(8, now))
    } else {
        None
    }
}

fn refusal(status: u16, body: &[u8]) -> StageError {
    let body = String::from_utf8_lossy(body);
    if status == 429
        && let Some(at) = new_allowance(&body, now())
    {
        return StageError::Later(at, anyhow!("today's free allowance is used up"));
    }
    // Gemini reports a bad key as a bad request.
    let status = if body.contains("API_KEY_INVALID") {
        401
    } else {
        status
    };
    let error = match status {
        401 | 403 => anyhow!("the model server answered {status}: is its key right?"),
        _ => anyhow!("the model server answered {status}"),
    };
    // 400 and 413 are about this reel; anything else is about the server.
    if matches!(status, 400 | 413 | 422) {
        StageError::Permanent(error)
    } else {
        StageError::Transient(error)
    }
}

impl ModelServer {
    pub fn new(base: &str, key: Key, timeout: Duration) -> anyhow::Result<Self> {
        check(base)?;
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(timeout)
                .connect_timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()?,
            base: base.to_string(),
            key,
        })
    }

    pub async fn post(&self, path: &str, body: &Value) -> Result<Value, StageError> {
        let mut request = self.client.post(format!("{}{path}", self.base)).json(body);
        match &self.key {
            Key::None => {}
            Key::Bearer(key) => request = request.bearer_auth(key.expose()),
            Key::Header(name, key) => request = request.header(*name, key.expose()),
        }
        let mut response = request
            .send()
            .await
            .map_err(|e| StageError::transient(e.without_url()))?;
        let status = response.status();
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| StageError::transient(e.without_url()))?
        {
            bytes.extend_from_slice(&chunk);
            if bytes.len() > MAX_REPLY_BYTES {
                return Err(StageError::Permanent(anyhow!(
                    "the model server's reply is too long"
                )));
            }
        }
        if !status.is_success() {
            return Err(refusal(status.as_u16(), &bytes));
        }
        serde_json::from_slice(&bytes).map_err(StageError::transient)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_http_stays_nearby() {
        for ok in [
            "http://127.0.0.1:8081",
            "http://localhost:1234",
            "http://eyes:8080",
            "https://models.example.com",
        ] {
            assert!(check(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://models.example.com",
            "http://192.168.1.4:8080",
            "ftp://eyes",
            "eyes",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_used_up_allowance_waits_for_the_next_day() {
        let body = br#"{"errors":[{"code":3036,"message":"You have used up your daily free allocation of 10,000 neurons."}]}"#;
        let before = now();
        let StageError::Later(at, _) = refusal(429, body) else {
            panic!("should wait");
        };
        assert!(at > before && at <= before + DAY + 60);
        assert_eq!(next(0, DAY * 3), DAY * 4 + 60);
        assert_eq!(next(0, DAY * 3 + 86_399), DAY * 4 + 60);
        // Gemini's day begins at 08:00.
        let per_day = "GenerateRequestsPerDayPerProjectPerModel-FreeTier";
        let hour = 60 * 60;
        assert_eq!(
            new_allowance(per_day, DAY * 3),
            Some(DAY * 3 + 8 * hour + 60)
        );
        assert_eq!(
            new_allowance(per_day, DAY * 3 + 9 * hour),
            Some(DAY * 4 + 8 * hour + 60)
        );
        let per_minute = b"GenerateRequestsPerMinutePerProjectPerModel-FreeTier";
        assert!(matches!(refusal(429, per_minute), StageError::Transient(_)));
        assert!(refusal(400, b"API_KEY_INVALID").is_transient());
        // Busy is not used up.
        let busy = refusal(429, b"Capacity temporarily exceeded, please try again.");
        assert!(matches!(busy, StageError::Transient(_)));
        assert!(!refusal(400, b"").is_transient());
    }
}
