//! Instagram messages by way of Zernio, whose Meta app is already approved, so the
//! bot needs none of its own: https://docs.zernio.com
//!
//! What arrives is rewritten to the shape of Meta's own webhook, so everything
//! behind this file is the same for both.

use std::{
    collections::HashMap,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{anyhow, bail};
use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    config::{Secret, ZernioConfig},
    error::StageError,
    instagram::{Card, Messenger},
    types::{now, truncate},
};

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_REPLY_BYTES: usize = 1024 * 1024;
const RETRIES: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];
/// How far the clocks may differ, and how long a copied delivery stays good.
const MAX_AGE_SECS: i64 = 300;
const WEBHOOK_NAME: &str = "gotcha";
/// Zernio keeps an upload for 7 days.
const HOSTED_SECS: i64 = 6 * 86_400;
const MAX_HOSTED: usize = 2000;
const EVENTS: [&str; 2] = ["message.received", "message.deleted"];

pub struct Zernio {
    http: reqwest::Client,
    base: String,
    key: Secret,
    account: Option<String>,
    /// Pictures uploaded lately by name: address and when.
    hosted: Mutex<HashMap<String, (String, i64)>>,
}

/// Signs deliveries. Made from the API key, so that there is one secret to keep.
fn webhook_secret(key: &Secret) -> String {
    let mut hash = Sha256::new();
    hash.update(b"gotcha/zernio-webhook/v1\0");
    hash.update(key.expose());
    hex::encode(hash.finalize())
}

/// Checks a delivery signed by https://www.standardwebhooks.com.
pub fn verify(key: &Secret, id: &str, sent_at: &str, signature: &str, body: &[u8]) -> bool {
    if !sent_at
        .parse::<i64>()
        .is_ok_and(|t| now().abs_diff(t) <= MAX_AGE_SECS as u64)
    {
        return false;
    }
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(webhook_secret(key).as_bytes()) else {
        return false;
    };
    mac.update(format!("{id}.{sent_at}.").as_bytes());
    mac.update(body);
    signature
        .split(' ')
        .filter_map(|part| STANDARD.decode(part.strip_prefix("v1,")?).ok())
        .any(|given| mac.clone().verify_slice(&given).is_ok())
}

pub enum Delivery {
    /// In the shape of Meta's webhook.
    Message(Value),
    /// Too long to be sent whole: the message has to be fetched.
    CutShort {
        conversation: String,
        message: String,
        sender: String,
    },
    Other,
}

fn text<'a>(value: &'a Value, at: &str) -> &'a str {
    value
        .pointer(at)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Safe to put into a path.
fn is_plain(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn rows(page: &Value) -> impl Iterator<Item = &Value> {
    let rows = page.get("data").and_then(Value::as_array);
    rows.into_iter().flatten()
}

/// What Meta called this attachment, which may come under several names.
fn attachment(value: &Value) -> Value {
    let kinds = ["/originalType", "/payload/type", "/type"].map(|at| text(value, at));
    let kind = if kinds.iter().any(|k| k.contains("reel")) {
        "ig_reel"
    } else if kinds
        .iter()
        .any(|k| matches!(*k, "ig_post" | "post" | "share"))
    {
        "ig_post"
    } else {
        kinds
            .iter()
            .find(|k| !k.is_empty())
            .copied()
            .unwrap_or_default()
    };
    let first = |places: &[&str]| {
        places
            .iter()
            .map(|at| text(value, at))
            .find(|s| !s.is_empty())
            .map(str::to_string)
    };
    json!({"type": kind, "payload": {
        "url": first(&["/payload/url", "/url"]),
        "title": first(&["/payload/title", "/title"]),
        "reel_video_id": value.pointer("/payload/reel_video_id"),
        "ig_post_media_id": value.pointer("/payload/ig_post_media_id"),
    }})
}

fn meta_shape(sender: &str, account: &str, id: &str, message: &Value, deleted: bool) -> Value {
    let attachments: Vec<Value> = message
        .get("attachments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(attachment)
        .collect();
    json!({"object": "instagram", "entry": [{"id": account, "messaging": [{
        "sender": {"id": sender},
        "recipient": {"id": account},
        "message": {
            "mid": id,
            "text": message.get("message"),
            "attachments": attachments,
            "is_deleted": deleted,
        },
    }]}]})
}

/// `account` is the one Instagram account the bot speaks for.
pub fn translate(body: &[u8], account: Option<&str>) -> anyhow::Result<Delivery> {
    let event: Value = serde_json::from_slice(body)?;
    let deleted = match text(&event, "/type") {
        "message.received" => false,
        "message.deleted" => true,
        _ => return Ok(Delivery::Other),
    };
    let message = event.pointer("/data/object").unwrap_or(&Value::Null);
    if account.is_none() || account != Some(text(message, "/accountId")) {
        return Ok(Delivery::Other);
    }
    let id = text(message, "/id");
    let sender = match text(message, "/senderId") {
        "" => text(&event, "/data/conversation/participantId"),
        sender => sender,
    };
    let cut = event.get("dataTruncated") == Some(&json!(true));
    if cut && !deleted {
        return Ok(Delivery::CutShort {
            conversation: text(message, "/conversationId").to_string(),
            message: id.to_string(),
            sender: sender.to_string(),
        });
    }
    if !cut
        && (text(message, "/platform") != "instagram" || text(message, "/direction") != "incoming")
    {
        return Ok(Delivery::Other);
    }
    Ok(Delivery::Message(meta_shape(
        sender,
        text(message, "/accountId"),
        id,
        message,
        deleted,
    )))
}

pub struct Conversation {
    pub id: String,
    /// Changes with every message in it.
    pub updated_at: String,
}

pub struct Listed {
    pub sent_at: String,
    pub deleted: bool,
    pub body: Value,
}

impl Zernio {
    pub fn new(config: &ZernioConfig) -> anyhow::Result<Self> {
        let url = url::Url::parse(&config.base_url)?;
        let local = matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback());
        if url.scheme() != "https" && !local {
            bail!("ZERNIO_BASE_URL must use https");
        }
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            base: config.base_url.clone(),
            key: config.api_key.clone(),
            account: config.account_id.clone(),
            hosted: Mutex::default(),
        })
    }

    async fn once(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        repeat_key: &str,
    ) -> Result<Value, StageError> {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(self.key.expose());
        if let Some(body) = body {
            request = request.header("idempotency-key", repeat_key).json(body);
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
                return Err(StageError::Permanent(anyhow!("Zernio's reply is too long")));
            }
        }
        let reply: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(reply);
        }
        let error = anyhow!(
            "Zernio answered {}: {} {}",
            status.as_u16(),
            truncate(text(&reply, "/error/code"), 60),
            truncate(text(&reply, "/error/message"), 200)
        );
        let busy = status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS;
        Err(if busy {
            StageError::Transient(error)
        } else {
            StageError::Permanent(error)
        })
    }

    /// A new one each time, also after a restart.
    fn repeat_key(&self) -> String {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let mut hash = Sha256::new();
        hash.update(self.key.expose());
        hash.update(now().to_le_bytes());
        hash.update(std::process::id().to_le_bytes());
        hash.update(COUNT.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        hex::encode(hash.finalize())
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, StageError> {
        // The same for every attempt, so that a message which did arrive is not sent twice.
        let repeat_key = self.repeat_key();

        let mut pauses = RETRIES.iter();
        loop {
            match self.once(method.clone(), path, body, &repeat_key).await {
                Err(e) if e.is_transient() => match pauses.next() {
                    Some(pause) => tokio::time::sleep(*pause).await,
                    None => return Err(e),
                },
                result => return result,
            }
        }
    }

    async fn send(&self, to: &str, mut message: Value) -> Result<(), StageError> {
        let account = self.account()?;
        // On Instagram a conversation goes by the id of the person in it.
        message["conversationId"] = json!(to);
        message["accountId"] = json!(account);
        self.call(Method::POST, "/messages", Some(&message)).await?;
        Ok(())
    }

    /// A message that was cut short, in the shape of Meta's webhook.
    pub async fn fetch(
        &self,
        conversation: &str,
        id: &str,
        sender: &str,
    ) -> Result<Option<Value>, StageError> {
        if !is_plain(conversation) {
            return Ok(None);
        }
        let path = format!("/conversations/{conversation}/messages?sort=sent-desc&limit=20");
        let page = self.call(Method::GET, &path, None).await?;
        let found = page
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|m| {
                ["/platformMessageId", "/id"]
                    .iter()
                    .any(|at| text(m, at) == id)
            });
        Ok(found.map(|message| {
            let from = match text(message, "/senderId") {
                "" => sender,
                from => from,
            };
            let account = self.account.as_deref().unwrap_or_default();
            meta_shape(from, account, id, message, false)
        }))
    }

    fn account(&self) -> Result<&str, StageError> {
        let account = self.account.as_deref();
        account.ok_or_else(|| {
            StageError::Permanent(anyhow!("ZERNIO_ACCOUNT_ID is not set (run whoami)"))
        })
    }

    /// The ones with the newest messages.
    pub async fn conversations(&self) -> Result<Vec<Conversation>, StageError> {
        let account = self.account()?;
        let path = format!("/conversations?platform=instagram&accountId={account}&limit=50");
        let page = self.call(Method::GET, &path, None).await?;
        Ok(rows(&page)
            .map(|c| Conversation {
                id: text(c, "/id").to_string(),
                updated_at: text(c, "/updatedAt").to_string(),
            })
            .filter(|c| is_plain(&c.id) && !c.updated_at.is_empty())
            .collect())
    }

    /// What people wrote in a conversation lately, oldest first.
    pub async fn messages(&self, conversation: &str) -> Result<Vec<Listed>, StageError> {
        let account = self.account()?;
        if !is_plain(conversation) {
            return Ok(Vec::new());
        }
        let path = format!("/conversations/{conversation}/messages?sort=sent-desc&limit=50");
        let page = self.call(Method::GET, &path, None).await?;
        let mut messages: Vec<Listed> = rows(&page)
            .filter(|m| text(m, "/direction") == "incoming")
            .map(|m| {
                let deleted = m.get("isDeleted") == Some(&json!(true));
                Listed {
                    sent_at: text(m, "/sentAt").to_string(),
                    deleted,
                    body: meta_shape(text(m, "/senderId"), account, text(m, "/id"), m, deleted),
                }
            })
            .collect();
        messages.reverse();
        Ok(messages)
    }

    /// The connected Instagram accounts: id and username.
    pub async fn accounts(&self) -> Result<Vec<(String, String)>, StageError> {
        let page = self
            .call(Method::GET, "/accounts?platform=instagram", None)
            .await?;
        Ok(page
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|a| (text(a, "/id").to_string(), text(a, "/username").to_string()))
            .collect())
    }

    /// Has messages to the account delivered to this server.
    pub async fn subscribe(&self, public_base_url: &str) -> Result<(), StageError> {
        let account = self.account()?;
        // One from before would deliver everything twice.
        let hooks = self.call(Method::GET, "/webhooks", None).await?;
        let old = hooks.get("data").and_then(Value::as_array);
        for hook in old.into_iter().flatten() {
            let id = text(hook, "/id");
            if text(hook, "/name") == WEBHOOK_NAME && !id.is_empty() {
                self.call(Method::DELETE, &format!("/webhooks/{id}"), None)
                    .await?;
            }
        }
        let hook = json!({
            "name": WEBHOOK_NAME,
            "url": format!("{public_base_url}/webhook/zernio"),
            "events": EVENTS,
            "accountIds": [account],
            "secret": webhook_secret(&self.key),
        });
        self.call(Method::POST, "/webhooks", Some(&hook)).await?;
        Ok(())
    }
}

#[async_trait]
impl Messenger for Zernio {
    async fn send_text(&self, recipient_id: &str, text: &str) -> Result<(), StageError> {
        for part in crate::instagram::meta::split_message(text) {
            self.send(recipient_id, json!({"message": part})).await?;
        }
        Ok(())
    }

    async fn send_video(&self, recipient_id: &str, url: &str) -> Result<(), StageError> {
        let message = json!({"attachmentUrl": url, "attachmentType": "video"});
        self.send(recipient_id, message).await
    }

    async fn send_cards(
        &self,
        recipient_id: &str,
        cards: &[Card],
        more: bool,
    ) -> Result<(), StageError> {
        let element = |card: &Card| {
            let mut element = json!({
                "title": card.title,
                "subtitle": card.subtitle,
            });
            if let Some(link) = &card.link {
                element["buttons"] = json!([{"type": "url", "title": card.action, "url": link}]);
            }
            if let Some(picture) = &card.picture {
                element["imageUrl"] = json!(picture);
            }
            element
        };
        let elements: Vec<Value> = cards.iter().map(element).collect();
        let mut message = json!({"template": {"type": "generic", "elements": elements}});
        if more {
            message["quickReplies"] = json!([{"title": "Show more", "payload": "more"}]);
        }
        self.send(recipient_id, message).await
    }

    async fn shared_file(&self, sender: &str, message: &str, index: u32) -> Option<String> {
        if !is_plain(sender) || !is_plain(message) {
            return None;
        }
        let path = format!("/conversations/{sender}/messages/{message}/attachments/{index}");
        let found = self.once(Method::GET, &path, None, "").await.ok()?;
        let url = text(&found, "/url");
        (!url.is_empty()).then(|| url.to_string())
    }

    async fn host_picture(&self, name: &str, jpeg: Vec<u8>) -> Option<String> {
        let hosted = || self.hosted.lock().unwrap_or_else(PoisonError::into_inner);
        let known = hosted().get(name).cloned();
        if let Some((url, at)) = known
            && now() - at < HOSTED_SECS
        {
            return Some(url);
        }
        const EDGE: &str = "gotcha-picture-edge";
        let mut body = format!(
            "--{EDGE}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"cover.jpg\"\r\n\
             Content-Type: image/jpeg\r\n\r\n"
        )
        .into_bytes();
        body.extend(jpeg);
        body.extend(format!("\r\n--{EDGE}--\r\n").bytes());
        let answer = self
            .http
            .post(format!("{}/media/uploads", self.base))
            .bearer_auth(self.key.expose())
            .header("idempotency-key", self.repeat_key())
            .header(
                "content-type",
                format!("multipart/form-data; boundary={EDGE}"),
            )
            .body(body)
            .send()
            .await
            .ok()?;
        let status = answer.status();
        let answer: Value = answer.json().await.ok()?;
        let url = text(&answer, "/url");
        if !status.is_success() || !url.starts_with("https://") {
            tracing::warn!(status = status.as_u16(), "Zernio did not take a picture");
            return None;
        }
        let mut hosted = hosted();
        if hosted.len() >= MAX_HOSTED {
            hosted.clear();
        }
        hosted.insert(name.to_string(), (url.to_string(), now()));
        Some(url.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instagram::{InboundEvent, parse_events};
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };

    fn sign(key: &Secret, id: &str, at: &str, body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(webhook_secret(key).as_bytes()).unwrap();
        mac.update(format!("{id}.{at}.").as_bytes());
        mac.update(body);
        format!("v1,{}", STANDARD.encode(mac.finalize().into_bytes()))
    }

    #[test]
    fn only_fresh_and_genuine_deliveries_pass() {
        let key = Secret::new("sk_1");
        let at = now().to_string();
        let good = sign(&key, "e1", &at, b"body");
        assert!(verify(&key, "e1", &at, &good, b"body"));
        assert!(verify(&key, "e1", &at, &format!("v1,AAAA {good}"), b"body"));
        assert!(!verify(&key, "e1", &at, &good, b"other"));
        assert!(!verify(&key, "e2", &at, &good, b"body"));
        assert!(!verify(&Secret::new("sk_2"), "e1", &at, &good, b"body"));
        assert!(!verify(&key, "e1", &at, "", b"body"));
        let old = (now() - 600).to_string();
        assert!(!verify(
            &key,
            "e1",
            &old,
            &sign(&key, "e1", &old, b"body"),
            b"body"
        ));
    }

    fn event(kind: &str, object: Value) -> Vec<u8> {
        let mut base = json!({"id": "mid1", "conversationId": "c1", "accountId": "acc",
            "platform": "instagram", "direction": "incoming", "message": null,
            "senderId": "777", "attachments": []});
        for (key, value) in object.as_object().unwrap() {
            base[key] = value.clone();
        }
        json!({"id": "evt_1", "type": kind, "apiVersion": 2, "data": {"object": base}})
            .to_string()
            .into_bytes()
    }

    fn events(body: &[u8]) -> Vec<InboundEvent> {
        match translate(body, Some("acc")).unwrap() {
            Delivery::Message(m) => parse_events(m.to_string().as_bytes()).unwrap(),
            _ => vec![],
        }
    }

    #[test]
    fn a_shared_reel_keeps_its_video_and_caption() {
        let video = "https://lookaside.fbsbx.com/ig_messaging_cdn/?asset_id=1";
        for attached in [
            json!({"type": "ig_reel", "url": video, "payload": {"title": "momos", "reel_video_id": "9"}}),
            json!({"type": "video", "originalType": "ig_reel", "payload": {"url": video, "title": "momos", "reel_video_id": 9}}),
        ] {
            let got = events(&event(
                "message.received",
                json!({"attachments": [attached]}),
            ));
            let [
                InboundEvent::Media {
                    sender_id,
                    message_id,
                    url,
                    title,
                    reel_video_id,
                    ..
                },
            ] = got.as_slice()
            else {
                panic!("{got:?}");
            };
            assert_eq!((sender_id.as_str(), message_id.as_str()), ("777", "mid1"));
            assert_eq!(url.as_deref(), Some(video));
            assert_eq!(title.as_deref(), Some("momos"));
            assert_eq!(reel_video_id.as_deref(), Some("9"));
        }
    }

    #[test]
    fn only_messages_to_the_bot_count() {
        let hello = json!({"message": "momos"});
        assert!(matches!(
            events(&event("message.received", hello.clone())).as_slice(),
            [InboundEvent::Text { text, .. }] if text == "momos"
        ));
        assert!(matches!(
            events(&event("message.deleted", hello.clone())).as_slice(),
            [InboundEvent::Deleted { .. }]
        ));
        assert!(events(&event("message.sent", hello)).is_empty());
        for other in [
            json!({"direction": "outgoing", "message": "x"}),
            json!({"platform": "facebook", "message": "x"}),
            json!({"accountId": "my own account", "message": "x"}),
        ] {
            assert!(events(&event("message.received", other)).is_empty());
        }
        // Until the account is named, nobody is answered.
        let body = event("message.received", json!({"message": "x"}));
        assert!(matches!(translate(&body, None).unwrap(), Delivery::Other));
        assert!(translate(b"nope", Some("acc")).is_err());
    }

    fn client(server: &MockServer) -> Zernio {
        Zernio::new(&ZernioConfig {
            api_key: Secret::new("sk_1"),
            account_id: Some("acc".into()),
            base_url: server.uri(),
        })
        .unwrap()
    }

    #[tokio::test]
    async fn a_retried_reply_is_the_same_reply() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/messages"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "m"})))
            .mount(&server)
            .await;
        client(&server).send_text("777", "Saved #1.").await.unwrap();
        let sent = server.received_requests().await.unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(
            sent[0].headers["idempotency-key"],
            sent[1].headers["idempotency-key"]
        );
        assert_eq!(sent[1].headers["authorization"], "Bearer sk_1");
        let body: Value = serde_json::from_slice(&sent[1].body).unwrap();
        assert_eq!(
            body,
            json!({"conversationId": "777", "accountId": "acc", "message": "Saved #1."})
        );
    }

    #[tokio::test]
    async fn cards_carry_a_button_and_a_picture_if_there_is_one() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"messageId": "m"})))
            .mount(&server)
            .await;
        let card = |picture: Option<&str>| Card {
            title: "Hakka noodles".into(),
            subtitle: "food, saved today".into(),
            link: Some("https://www.instagram.com/reel/a/".into()),
            action: "Watch",
            picture: picture.map(Into::into),
        };
        let cards = [card(Some("https://x.fbcdn.net/a.jpg")), card(None)];
        for more in [true, false] {
            client(&server)
                .send_cards("777", &cards, more)
                .await
                .unwrap();
        }
        let sent = server.received_requests().await.unwrap();
        let [body, last]: [Value; 2] =
            [0, 1].map(|i| serde_json::from_slice(&sent[i].body).unwrap());
        assert_eq!(body["quickReplies"][0]["title"], "Show more");
        assert_eq!(last.get("quickReplies"), None);
        let elements = &body["template"]["elements"];
        assert_eq!(elements[0]["imageUrl"], "https://x.fbcdn.net/a.jpg");
        assert_eq!(elements[1].get("imageUrl"), None);
        assert_eq!(elements[0]["buttons"][0]["title"], "Watch");
        assert_eq!(elements[1]["buttons"][0]["url"], json!(cards[1].link));
    }

    #[tokio::test]
    async fn a_picture_is_uploaded_once() {
        let server = MockServer::start().await;
        let answer =
            json!({"id": "u", "status": "completed", "url": "https://media.example/1.jpg"});
        Mock::given(method("POST"))
            .and(path("/media/uploads"))
            .respond_with(ResponseTemplate::new(201).set_body_json(answer))
            .expect(1)
            .mount(&server)
            .await;
        let zernio = client(&server);
        for _ in 0..2 {
            let url = zernio.host_picture("1", b"\xff\xd8jpeg".to_vec()).await;
            assert_eq!(url.as_deref(), Some("https://media.example/1.jpg"));
        }
        let sent = server.received_requests().await.unwrap().remove(0);
        // Zernio refuses an upload without it.
        assert!(sent.headers.contains_key("idempotency-key"));
        let edge = sent.headers["content-type"].to_str().unwrap();
        let edge = edge.strip_prefix("multipart/form-data; boundary=").unwrap();
        let body = String::from_utf8_lossy(&sent.body).into_owned();
        assert!(body.starts_with(&format!(
            "--{edge}\r\nContent-Disposition: form-data; name=\"file\""
        )));
        assert!(body.ends_with(&format!("jpeg\r\n--{edge}--\r\n")), "{body}");
    }

    #[tokio::test]
    async fn a_long_message_is_fetched_whole() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/conversations/c1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [
                {"id": "z", "platformMessageId": "other", "message": "no"},
                {"id": "y", "platformMessageId": "mid1", "message": "the long one"},
            ]})))
            .mount(&server)
            .await;
        let mut body: Value =
            serde_json::from_slice(&event("message.received", json!({}))).unwrap();
        body["dataTruncated"] = json!(true);
        let Delivery::CutShort {
            conversation,
            message,
            sender,
        } = translate(body.to_string().as_bytes(), Some("acc")).unwrap()
        else {
            panic!("should be fetched");
        };
        let zernio = client(&server);
        let whole = zernio.fetch(&conversation, &message, &sender).await;
        let whole = whole.unwrap().unwrap().to_string();
        assert!(matches!(
            parse_events(whole.as_bytes()).unwrap().as_slice(),
            [InboundEvent::Text { text, .. }] if text == "the long one"
        ));
        assert!(zernio.fetch("../x", "m", "s").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn subscribing_replaces_the_old_webhook() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/webhooks"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [
                {"id": "w1", "name": "gotcha"}, {"id": "w2", "name": "something else"}]})))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/webhooks/w1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/webhooks"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "w3"})))
            .expect(1)
            .mount(&server)
            .await;
        client(&server)
            .subscribe("https://bot.example.com")
            .await
            .unwrap();
        let last = server.received_requests().await.unwrap().pop().unwrap();
        let hook: Value = serde_json::from_slice(&last.body).unwrap();
        assert_eq!(hook["url"], "https://bot.example.com/webhook/zernio");
        assert_eq!(hook["accountIds"], json!(["acc"]));
        assert_ne!(
            hook["secret"], "sk_1",
            "the key itself is never sent as one"
        );
    }
}
