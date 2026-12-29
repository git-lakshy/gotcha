//! Asks the public site whether somebody is on its waitlist.

use std::time::Duration;

use anyhow::anyhow;
use reqwest::StatusCode;
use serde_json::{Value, json};
use url::Url;

use crate::{
    config::{Secret, WaitlistConfig},
    error::StageError,
};

/// Short, because everybody's messages wait for the answer.
const TIMEOUT: Duration = Duration::from_secs(5);

pub struct Waitlist {
    http: reqwest::Client,
    url: Url,
    key: Secret,
}

impl Waitlist {
    pub fn new(config: &WaitlistConfig) -> anyhow::Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()?,
            url: Url::parse(&config.page)?.join("/waitlist/has")?,
            key: config.key.clone(),
        })
    }

    pub async fn has(&self, username: &str) -> Result<bool, StageError> {
        if username.is_empty() {
            return Ok(false);
        }
        let failed = |e: reqwest::Error| StageError::transient(e.without_url());
        let response = self
            .http
            .post(self.url.clone())
            .bearer_auth(self.key.expose())
            .json(&json!({ "username": username.to_lowercase() }))
            .send()
            .await
            .map_err(failed)?;
        let status = response.status();
        if !status.is_success() {
            let error = anyhow!("the waitlist answered {}", status.as_u16());
            let busy = status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS;
            return Err(if busy {
                StageError::Transient(error)
            } else {
                StageError::Permanent(error)
            });
        }
        let answer: Value = response.json().await.map_err(failed)?;
        Ok(answer.get("on") == Some(&Value::Bool(true)))
    }
}
