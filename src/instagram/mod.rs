//! Messages in and out, by Meta's own API or by way of Zernio, and what Instagram
//! shows of a post without an account.

pub mod inbox;
pub mod links;
pub mod meta;
pub mod public;
pub mod token;
pub mod webhook;
pub mod zernio;

use async_trait::async_trait;

pub use meta::Meta;
pub use webhook::{InboundEvent, parse_events, verify_signature};

use crate::error::StageError;

/// One card of a row that people swipe through. Instagram shows them on phones only.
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
    /// Ten at most. With `more`, a button below them says "Show more", and a tap on
    /// it arrives as that text.
    async fn send_cards(
        &self,
        recipient_id: &str,
        cards: &[Card],
        more: bool,
    ) -> Result<(), StageError>;
}
