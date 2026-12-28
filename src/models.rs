//! Model servers reached over HTTP: Cloudflare Workers AI, which is free up to a
//! daily allowance, or one you run yourself.

use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use serde_json::Value;

use crate::{config::Secret, error::StageError, types::now};

const MAX_REPLY_BYTES: usize = 1024 * 1024;
const DAY: i64 = 24 * 60 * 60;

pub struct ModelServer {
    client: reqwest::Client,
    base: String,
    key: Option<Secret>,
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

/// Workers AI hands out a new allowance at midnight UTC.
fn next_allowance(now: i64) -> i64 {
    now - now.rem_euclid(DAY) + DAY + 60
}

fn refusal(status: u16, body: &[u8]) -> StageError {
    let used_up = status == 429
        && String::from_utf8_lossy(body)
            .to_ascii_lowercase()
            .contains("daily free allocation");
    if used_up {
        return StageError::Later(
            next_allowance(now()),
            anyhow!("today's free model allowance is used up"),
        );
    }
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
    pub fn new(base: &str, key: Option<Secret>, timeout: Duration) -> anyhow::Result<Self> {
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
        if let Some(key) = &self.key {
            request = request.bearer_auth(key.expose());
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
        assert_eq!(next_allowance(DAY * 3), DAY * 4 + 60);
        assert_eq!(next_allowance(DAY * 3 + 86_399), DAY * 4 + 60);
        // Busy is not used up.
        let busy = refusal(429, b"Capacity temporarily exceeded, please try again.");
        assert!(matches!(busy, StageError::Transient(_)));
        assert!(!refusal(400, b"").is_transient());
    }
}
