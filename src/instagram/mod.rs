pub mod client;
pub mod webhook;

use async_trait::async_trait;

pub use client::InstagramClient;
pub use webhook::{InboundEvent, only_senders, parse_events, verify_signature};

use crate::error::StageError;

#[async_trait]
pub trait Messenger: Send + Sync {
    /// Text longer than Instagram's 1000-byte limit is split into several messages.
    async fn send_text(&self, recipient_id: &str, text: &str) -> Result<(), StageError>;
    /// `url` must be publicly reachable over https, 25 MB at most.
    async fn send_video(&self, recipient_id: &str, url: &str) -> Result<(), StageError>;
}
