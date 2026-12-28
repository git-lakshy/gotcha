pub mod client;
pub mod webhook;

use async_trait::async_trait;
use serde_json::{Value, json};

pub use client::InstagramClient;
pub use webhook::{InboundEvent, only_senders, parse_events, verify_signature};

use crate::error::StageError;

pub struct Conversation {
    pub id: String,
    /// Changes with every message in it.
    pub updated_at: String,
}

/// Something a person wrote, as a list of messages gives it.
pub struct Listed {
    pub sent_at: String,
    pub deleted: bool,
    /// In the shape of a webhook delivery.
    pub body: Value,
}

/// Where new messages can be asked for.
#[async_trait]
pub trait Inbox: Send + Sync {
    /// Keeps what was read here apart from what was read elsewhere.
    fn name(&self) -> &'static str;
    /// The ones with the newest messages.
    async fn conversations(&self) -> Result<Vec<Conversation>, StageError>;
    /// What people wrote in a conversation lately, oldest first.
    async fn messages(&self, conversation: &str) -> Result<Vec<Listed>, StageError>;
}

/// Safe to put into a path.
pub(crate) fn is_plain(id: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'=');
    !id.is_empty() && id.bytes().all(plain)
}

pub(crate) fn rows(page: &Value) -> impl Iterator<Item = &Value> {
    let rows = page.get("data").and_then(Value::as_array);
    rows.into_iter().flatten()
}

/// One message the way Meta's webhook delivers it.
pub(crate) fn delivery(
    sender: &str,
    account: &str,
    id: &str,
    text: Option<&Value>,
    attachments: Vec<Value>,
    deleted: bool,
) -> Value {
    json!({"object": "instagram", "entry": [{"id": account, "messaging": [{
        "sender": {"id": sender},
        "recipient": {"id": account},
        "message": {
            "mid": id,
            "text": text,
            "attachments": attachments,
            "is_deleted": deleted,
        },
    }]}]})
}

#[async_trait]
pub trait Messenger: Send + Sync {
    /// Text longer than Instagram's 1000-byte limit is split into several messages.
    async fn send_text(&self, recipient_id: &str, text: &str) -> Result<(), StageError>;
    /// `url` must be publicly reachable over https, 25 MB at most.
    async fn send_video(&self, recipient_id: &str, url: &str) -> Result<(), StageError>;
}
