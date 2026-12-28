//! Turns speech into text, for the models that only look.

use std::{sync::Arc, time::Duration};

use anyhow::anyhow;
use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use super::server::{Key, ModelServer};
use crate::{
    config::{Config, WorkersAi},
    error::StageError,
};

#[async_trait]
pub trait Transcriber: Send + Sync {
    /// `speech` is Ogg Opus. Returns "" when nothing is said.
    async fn transcribe(&self, speech: &[u8]) -> Result<String, StageError>;
}

pub struct NoTranscriber;

#[async_trait]
impl Transcriber for NoTranscriber {
    async fn transcribe(&self, _speech: &[u8]) -> Result<String, StageError> {
        Ok(String::new())
    }
}

pub fn build_transcriber(config: &Config) -> anyhow::Result<Arc<dyn Transcriber>> {
    Ok(match &config.workers_ai {
        Some(cloud) => Arc::new(CloudWhisper::new(cloud)?),
        None => Arc::new(NoTranscriber),
    })
}

/// Whisper on Cloudflare Workers AI.
pub struct CloudWhisper(ModelServer);

impl CloudWhisper {
    pub fn new(cloud: &WorkersAi) -> anyhow::Result<Self> {
        Ok(Self(ModelServer::new(
            &cloud.base_url,
            Key::Bearer(cloud.token.clone()),
            Duration::from_secs(3 * 60),
        )?))
    }
}

#[async_trait]
impl Transcriber for CloudWhisper {
    async fn transcribe(&self, speech: &[u8]) -> Result<String, StageError> {
        let body = json!({
            "audio": STANDARD.encode(speech),
            // Without these, Whisper makes up words for music and repeats itself.
            "vad_filter": true,
            "condition_on_previous_text": false,
        });
        let reply = self
            .0
            .post("/run/@cf/openai/whisper-large-v3-turbo", &body)
            .await?;
        reply
            .pointer("/result/text")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| StageError::Transient(anyhow!("the speech model sent no answer")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path},
    };

    fn config(pairs: &[(&str, &str)]) -> Config {
        Config::from_lookup(|k| pairs.iter().find(|p| p.0 == k).map(|p| p.1.to_string())).unwrap()
    }

    #[tokio::test]
    async fn no_model_means_no_transcript() {
        let ears = build_transcriber(&config(&[])).unwrap();
        assert_eq!(ears.transcribe(b"OggS").await.unwrap(), "");
    }

    #[tokio::test]
    async fn workers_ai_gets_the_speech_and_the_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/run/@cf/openai/whisper-large-v3-turbo"))
            .and(header("authorization", "Bearer t0ken"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"success": true, "result": {"text": "chowmein in indiranagar"}}),
            ))
            .mount(&server)
            .await;
        let ears = build_transcriber(&config(&[
            ("WORKERS_AI_ACCOUNT", "0123456789abcdef0123456789abcdef"),
            ("WORKERS_AI_TOKEN", "t0ken"),
            ("WORKERS_AI_BASE_URL", &server.uri()),
        ]))
        .unwrap();
        assert_eq!(
            ears.transcribe(b"OggS").await.unwrap(),
            "chowmein in indiranagar"
        );
        let sent = server.received_requests().await.unwrap().remove(0);
        let sent: Value = serde_json::from_slice(&sent.body).unwrap();
        assert_eq!(sent["audio"], "T2dnUw==");
    }
}
