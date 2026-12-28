pub mod client;
pub mod webhook;

use async_trait::async_trait;

pub use client::InstagramClient;
pub use webhook::{InboundEvent, only_senders, parse_events, verify_signature};

use crate::error::StageError;

/// One of a row that is swiped through. Instagram shows them on phones only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// At most 80 characters, as is the subtitle.
    pub title: String,
    pub subtitle: String,
    /// Opened by the button.
    pub link: String,
    /// Address of a picture. Instagram follows no redirect to it.
    pub picture: Option<String>,
}

#[async_trait]
pub trait Messenger: Send + Sync {
    /// Text longer than Instagram's 1000-byte limit is split into several messages.
    async fn send_text(&self, recipient_id: &str, text: &str) -> Result<(), StageError>;
    /// `url` must be publicly reachable over https, 25 MB at most.
    async fn send_video(&self, recipient_id: &str, url: &str) -> Result<(), StageError>;
    /// Ten at most.
    async fn send_cards(&self, recipient_id: &str, cards: &[Card]) -> Result<(), StageError>;
}
