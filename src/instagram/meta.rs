//! Graph API client.
//!
//! The access token must never reach a log: errors are built without URLs (the
//! refresh call carries the token in its query) and text quoted from the server
//! is scrubbed.

use std::{
    net::IpAddr,
    sync::{PoisonError, RwLock},
    time::Duration,
};

use anyhow::{anyhow, bail};
use async_trait::async_trait;
use reqwest::{RequestBuilder, StatusCode};
use serde_json::{Value, json};
use url::Url;

use super::{Card, Conversation, Inbox, Listed, Messenger, delivery, is_plain, rows};
use crate::{config::Secret, error::StageError, types::truncate};

/// Instagram's limit for one message, in bytes of UTF-8.
const MAX_MESSAGE_BYTES: usize = 1000;
/// Keeps one runaway reply from flooding the chat.
const MAX_PARTS: usize = 10;
const CUT_MARK: &str = "…";
/// Twenty messages with the long addresses of what was shared in them.
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const SEND_RETRIES: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];

#[derive(Debug)]
pub struct RefreshedToken {
    pub access_token: Secret,
    pub expires_in_secs: u64,
}

pub struct Meta {
    http: reqwest::Client,
    /// Without a trailing slash.
    api_base: String,
    refresh_url: Url,
    token: RwLock<Secret>,
    send_retries: [Duration; 2],
    /// The bot's own id, once asked for.
    own_id: tokio::sync::OnceCell<String>,
}

impl Meta {
    /// `api_base` includes the version, e.g. `https://graph.instagram.com/v27.0`.
    pub fn new(api_base: &str, access_token: Secret) -> anyhow::Result<Self> {
        Self::with_timeout(api_base, access_token, REQUEST_TIMEOUT)
    }

    fn with_timeout(
        api_base: &str,
        access_token: Secret,
        timeout: Duration,
    ) -> anyhow::Result<Self> {
        // The URL is left out of these messages in case someone put a token in it.
        let base = Url::parse(api_base).map_err(|_| anyhow!("the API base is not a URL"))?;
        let loopback = is_loopback(&base);
        match base.scheme() {
            "https" => {}
            "http" if loopback => {}
            _ => bail!("the API base must use https"),
        }
        if !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || base.host().is_none()
        {
            bail!("the API base must be a plain URL");
        }
        if access_token.expose().is_empty() {
            bail!("the access token is empty");
        }
        let http = reqwest::Client::builder()
            // A redirect could carry the token to another server.
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .no_proxy()
            .https_only(!loopback)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(timeout)
            .build()?;
        Ok(Self {
            http,
            refresh_url: refresh_url(&base),
            api_base: base.as_str().trim_end_matches('/').to_owned(),
            token: RwLock::new(access_token),
            send_retries: SEND_RETRIES,
            own_id: tokio::sync::OnceCell::new(),
        })
    }

    pub fn set_token(&self, token: Secret) {
        *self.token.write().unwrap_or_else(PoisonError::into_inner) = token;
    }

    fn token(&self) -> Secret {
        self.token
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// `GET /refresh_access_token` on the unversioned host.
    pub async fn refresh_token(&self) -> Result<RefreshedToken, StageError> {
        let token = self.token();
        let request = self.http.get(self.refresh_url.clone()).query(&[
            ("grant_type", "ig_refresh_token"),
            ("access_token", token.expose()),
        ]);
        let body = execute(request, &token).await?;
        let access_token = body
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| unexpected("token refresh returned no token"))?;
        let expires_in_secs = body
            .get("expires_in")
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
            .filter(|secs| *secs > 0)
            .ok_or_else(|| unexpected("token refresh returned no lifetime"))?;
        Ok(RefreshedToken {
            access_token: Secret::new(access_token),
            expires_in_secs,
        })
    }

    /// The account's professional user id, as seen in webhooks.
    pub async fn account_id(&self) -> Result<String, StageError> {
        let token = self.token();
        let request = self
            .http
            .get(format!("{}/me", self.api_base))
            .query(&[("fields", "user_id,username")])
            .bearer_auth(token.expose());
        let body = execute(request, &token).await?;
        let user = body
            .get("data")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .unwrap_or(&body);
        match user.get("user_id") {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(Value::Number(n)) => n.as_u64().map(|n| n.to_string()),
            _ => None,
        }
        .ok_or_else(|| unexpected("account lookup returned no user id"))
    }

    pub async fn subscribe(&self) -> Result<(), StageError> {
        let token = self.token();
        let request = self
            .http
            .post(format!("{}/me/subscribed_apps", self.api_base))
            .query(&[("subscribed_fields", "messages")])
            .bearer_auth(token.expose());
        let body = execute(request, &token).await?;
        if body.get("success").and_then(Value::as_bool) == Some(true) {
            Ok(())
        } else {
            Err(unexpected("webhook subscription was not confirmed"))
        }
    }

    async fn send(&self, recipient_id: &str, message: Value) -> Result<(), StageError> {
        if recipient_id.is_empty() {
            return Err(unexpected("no recipient to send to"));
        }
        let body = json!({"recipient": {"id": recipient_id}, "message": message});
        let mut pauses = self.send_retries.iter();
        loop {
            let token = self.token();
            let request = self
                .http
                .post(format!("{}/me/messages", self.api_base))
                .bearer_auth(token.expose())
                .json(&body);
            // Any 2xx without an error object counts as sent: retrying a delivered
            // message would post it twice.
            let Err(error) = execute(request, &token).await.or_else(accept_unreadable) else {
                return Ok(());
            };
            // One message at a time, so the parts already sent are not repeated.
            match pauses.next() {
                Some(pause) if error.is_transient() && !maybe_delivered(&error) => {
                    tracing::debug!(%error, "sending again");
                    tokio::time::sleep(*pause).await;
                }
                _ => return Err(error),
            }
        }
    }
}

/// What was shared in a listed message. Meta gives only the address of the picture
/// or video, without the caption.
fn shared(message: &Value) -> Vec<Value> {
    let list = |key: &str| message.get(key).into_iter().flat_map(rows);
    let text = |value: &Value, at: &str| {
        let text = value.pointer(at).and_then(Value::as_str);
        text.filter(|t| !t.is_empty()).map(str::to_owned)
    };
    let attached = list("attachments").filter_map(|a| {
        let video = text(a, "/video_data/url");
        let url = video.or_else(|| text(a, "/image_data/url"))?;
        Some(json!({"type": "ig_reel", "payload": {"url": url}}))
    });
    let links = list("shares").filter_map(|s| {
        let url = text(s, "/link")?;
        let title = text(s, "/description").or_else(|| text(s, "/name"));
        Some(json!({"type": "ig_reel", "payload": {"url": url, "title": title}}))
    });
    let mut found: Vec<Value> = Vec::new();
    for one in links.chain(attached) {
        if !found
            .iter()
            .any(|f| f.pointer("/payload/url") == one.pointer("/payload/url"))
        {
            found.push(one);
        }
    }
    found
}

impl Meta {
    async fn own_id(&self) -> Result<&str, StageError> {
        let id = self.own_id.get_or_try_init(|| self.account_id()).await?;
        Ok(id)
    }

    async fn read(&self, path: &str, query: &[(&str, &str)]) -> Result<Value, StageError> {
        let token = self.token();
        let request = self
            .http
            .get(format!("{}{path}", self.api_base))
            .query(query)
            .bearer_auth(token.expose());
        execute(request, &token).await
    }
}

/// Needs the token and nothing else: no webhook, so no published app.
#[async_trait]
impl Inbox for Meta {
    fn name(&self) -> &'static str {
        "meta"
    }

    async fn conversations(&self, _since: Option<&str>) -> Result<Vec<Conversation>, StageError> {
        let query = [
            ("platform", "instagram"),
            ("fields", "id,updated_time"),
            ("limit", "50"),
        ];
        let page = self.read("/me/conversations", &query).await?;
        let text = |value: &Value, key: &str| {
            let text = value.get(key).and_then(Value::as_str);
            text.unwrap_or_default().to_string()
        };
        Ok(rows(&page)
            .map(|c| Conversation {
                id: text(c, "id"),
                updated_at: text(c, "updated_time"),
                person: String::new(),
                follows: false,
            })
            .filter(|c| is_plain(&c.id) && !c.updated_at.is_empty())
            .collect())
    }

    async fn messages(&self, conversation: &str) -> Result<Vec<Listed>, StageError> {
        if !is_plain(conversation) {
            return Ok(Vec::new());
        }
        let me = self.own_id().await?;
        // Meta tells the content of the newest 20 only.
        let fields = "messages.limit(20){id,created_time,from,message,attachments,shares}";
        let page = self
            .read(&format!("/{conversation}"), &[("fields", fields)])
            .await?;
        let mut messages: Vec<Listed> = page
            .get("messages")
            .into_iter()
            .flat_map(rows)
            .filter_map(|m| {
                let sender = m.pointer("/from/id")?.as_str()?;
                if sender == me {
                    return None;
                }
                let text = m.get("message").filter(|t| t.as_str() != Some(""));
                let id = m.get("id")?.as_str()?;
                Some(Listed {
                    sent_at: m.get("created_time")?.as_str()?.to_string(),
                    deleted: false,
                    body: delivery(sender, me, id, text, shared(m), false),
                })
            })
            .collect();
        messages.reverse();
        Ok(messages)
    }
}

#[async_trait]
impl Messenger for Meta {
    async fn send_text(&self, recipient_id: &str, text: &str) -> Result<(), StageError> {
        for part in split_message(text) {
            self.send(recipient_id, json!({"text": part})).await?;
        }
        Ok(())
    }

    async fn send_video(&self, recipient_id: &str, url: &str) -> Result<(), StageError> {
        if !Url::parse(url).is_ok_and(|u| u.scheme() == "https" && u.host().is_some()) {
            return Err(unexpected("the video link must be https"));
        }
        let message = json!({"attachment": {"type": "video", "payload": {"url": url}}});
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
                "buttons": [{"type": "web_url", "title": "Watch", "url": card.link}],
            });
            if let Some(picture) = &card.picture {
                element["image_url"] = json!(picture);
            }
            element
        };
        let elements: Vec<Value> = cards.iter().map(element).collect();
        let payload = json!({"template_type": "generic", "elements": elements});
        let mut message = json!({"attachment": {"type": "template", "payload": payload}});
        if more {
            let button = json!({"content_type": "text", "title": "Show more", "payload": "more"});
            message["quick_replies"] = json!([button]);
        }
        self.send(recipient_id, message).await
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => d == "localhost",
        Some(url::Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
        Some(url::Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        None => false,
    }
}

/// The refresh endpoint lives beside, not under, the version segment.
fn refresh_url(base: &Url) -> Url {
    let mut segments: Vec<&str> = base.path().split('/').filter(|s| !s.is_empty()).collect();
    let versioned = segments.last().is_some_and(|last| {
        last.strip_prefix('v')
            .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
    });
    if versioned {
        segments.pop();
    }
    segments.push("refresh_access_token");
    let mut url = base.clone();
    url.set_path(&segments.join("/"));
    url
}

#[derive(Debug, thiserror::Error)]
#[error("the API sent an unreadable success response")]
struct Unreadable;

fn accept_unreadable(error: StageError) -> Result<Value, StageError> {
    match &error {
        StageError::Transient(e) if e.is::<Unreadable>() => Ok(Value::Null),
        _ => Err(error),
    }
}

fn unexpected(reason: &'static str) -> StageError {
    StageError::permanent(anyhow!(reason))
}

/// The request left but no answer came back, so it may well have been acted on.
#[derive(Debug, thiserror::Error)]
#[error("no answer from the API: {0}")]
struct Unanswered(reqwest::Error);

fn maybe_delivered(error: &StageError) -> bool {
    matches!(error, StageError::Transient(e) if e.is::<Unanswered>())
}

fn network_error(e: reqwest::Error) -> StageError {
    let builder = e.is_builder();
    // A connection that was never made carried nothing.
    let connect = e.is_connect();
    let e = e.without_url();
    let error = if builder || connect {
        anyhow!(e)
    } else {
        anyhow!(Unanswered(e))
    };
    let error = error.context("Instagram API request failed");
    if builder {
        StageError::Permanent(error)
    } else {
        StageError::Transient(error)
    }
}

async fn execute(request: RequestBuilder, token: &Secret) -> Result<Value, StageError> {
    let mut response = request.send().await.map_err(network_error)?;
    let status = response.status();
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= MAX_RESPONSE_BYTES => {
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            // Too long or cut off: the status still says what happened.
            Ok(Some(_)) => {
                bytes.clear();
                break;
            }
            Err(e) if status.is_success() => {
                tracing::debug!(error = %e.without_url(), "response body was cut off");
                bytes.clear();
                break;
            }
            Err(_) => break,
        }
    }
    let body: Option<Value> = serde_json::from_slice(&bytes).ok();
    let error = body.as_ref().and_then(|b| b.get("error"));
    if status.is_success() && error.is_none() {
        return body.ok_or_else(|| StageError::transient(Unreadable));
    }
    Err(api_error(status, error, token))
}

/// Meta documents no error format for this API; this follows the usual Graph one.
fn api_error(status: StatusCode, error: Option<&Value>, token: &Secret) -> StageError {
    let number = |key: &str| error.and_then(|e| e.get(key)).and_then(Value::as_i64);
    let code = number("code");
    let retry = status.is_server_error()
        || matches!(status.as_u16(), 408 | 425 | 429)
        // Unknown or unavailable service, and the rate limit family.
        || matches!(code, Some(1 | 2 | 4 | 17 | 32 | 341 | 613 | 80000..=80014))
        || error.and_then(|e| e.get("is_transient")).and_then(Value::as_bool) == Some(true);

    let mut text = format!("Instagram API answered {}", status.as_u16());
    if let Some(code) = code {
        text.push_str(&format!(", code {code}"));
    }
    if let Some(subcode) = number("error_subcode") {
        text.push_str(&format!(", subcode {subcode}"));
    }
    if let Some(message) = error.and_then(|e| e.get("message")).and_then(Value::as_str) {
        text.push_str(": ");
        text.push_str(&scrub(message, token));
    }
    if retry {
        StageError::Transient(anyhow!(text))
    } else {
        StageError::Permanent(anyhow!(text))
    }
}

fn scrub(message: &str, token: &Secret) -> String {
    let mut message = message.to_owned();
    if !token.expose().is_empty() {
        message = message.replace(token.expose(), "<redacted>");
    }
    let words: Vec<String> = message
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .map(|word| match word.split_once(['?', '=', '&']) {
            // A trailing question mark is punctuation, not a query.
            Some((head, query)) if !query.is_empty() => format!("{head}<redacted>"),
            _ => word.to_owned(),
        })
        .collect();
    truncate(&words.join(" "), 300).to_owned()
}

pub(crate) fn split_message(text: &str) -> Vec<String> {
    let mut rest = text.trim();
    let mut parts = Vec::new();
    while !rest.is_empty() {
        if rest.len() <= MAX_MESSAGE_BYTES {
            parts.push(rest.to_owned());
            break;
        }
        if parts.len() + 1 == MAX_PARTS {
            let head = truncate(rest, MAX_MESSAGE_BYTES - CUT_MARK.len()).trim_end();
            parts.push(format!("{head}{CUT_MARK}"));
            break;
        }
        // One byte past the limit, so a break right at the limit is found.
        let window = truncate(rest, MAX_MESSAGE_BYTES + 1);
        let at = window
            .rfind('\n')
            // An early line break would leave a tiny part; a later space is better.
            .filter(|i| *i >= MAX_MESSAGE_BYTES / 2)
            .or_else(|| window.rfind(char::is_whitespace))
            .filter(|i| *i > 0)
            .unwrap_or_else(|| truncate(rest, MAX_MESSAGE_BYTES).len());
        let (head, tail) = rest.split_at(at);
        parts.push(head.trim_end().to_owned());
        rest = tail.trim_start();
    }
    parts
}

#[cfg(test)]
mod tests {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, header, method, path, query_param},
    };

    use super::*;

    const TOKEN: &str = "IGAAsupersecrettoken123";

    fn client(base: &str) -> Meta {
        let mut client = Meta::new(base, Secret::new(TOKEN)).unwrap();
        client.send_retries = [Duration::from_millis(1); 2];
        client
    }

    async fn server_with(response: ResponseTemplate) -> (MockServer, Meta) {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(response)
            .mount(&server)
            .await;
        let client = client(&format!("{}/v27.0", server.uri()));
        (server, client)
    }

    fn ok() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({"recipient_id": "1", "message_id": "m"}))
    }

    fn no_token(error: &StageError) {
        let text = format!("{error} {error:?}");
        assert!(!text.contains(TOKEN), "{text}");
    }

    async fn sent_texts(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| {
                let body: Value = serde_json::from_slice(&r.body).unwrap();
                body["message"]["text"].as_str().unwrap().to_owned()
            })
            .collect()
    }

    #[test]
    fn requires_https_except_on_loopback() {
        for base in [
            "https://graph.instagram.com/v27.0",
            "https://graph.instagram.com/v27.0/",
            "http://127.0.0.1:1234/v27.0",
            "http://localhost:1234",
            "http://[::1]:9",
        ] {
            assert!(Meta::new(base, Secret::new("t")).is_ok(), "{base}");
        }
        for base in [
            "http://graph.instagram.com/v27.0",
            "http://127.0.0.1.evil.example",
            "http://localhost.evil.example",
            "http://192.168.1.1",
            "ftp://127.0.0.1",
            "file:///tmp/x",
            "https://user:pw@graph.instagram.com",
            "https://graph.instagram.com/v27.0?access_token=x",
            "https://graph.instagram.com/#f",
            "graph.instagram.com",
            "",
        ] {
            assert!(Meta::new(base, Secret::new("t")).is_err(), "{base}");
        }
        assert!(Meta::new("https://x.example", Secret::new("")).is_err());
    }

    #[test]
    fn refresh_uses_the_unversioned_host() {
        for (base, expected) in [
            (
                "https://graph.instagram.com/v27.0",
                "https://graph.instagram.com/refresh_access_token",
            ),
            (
                "https://graph.instagram.com",
                "https://graph.instagram.com/refresh_access_token",
            ),
            (
                "https://proxy.example/ig/v27.0/",
                "https://proxy.example/ig/refresh_access_token",
            ),
        ] {
            assert_eq!(refresh_url(&Url::parse(base).unwrap()).as_str(), expected);
        }
    }

    #[tokio::test]
    async fn sends_text_with_bearer_auth() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v27.0/me/messages"))
            .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
            .and(body_json(
                json!({"recipient": {"id": "42"}, "message": {"text": "hi 🍜"}}),
            ))
            .respond_with(ok())
            .expect(1)
            .mount(&server)
            .await;
        let client = client(&format!("{}/v27.0/", server.uri()));
        client.send_text("42", "  hi 🍜\n").await.unwrap();
        let request = &server.received_requests().await.unwrap()[0];
        assert!(request.url.query().is_none());
    }

    #[tokio::test]
    async fn sends_video_attachments_over_https_only() {
        let server = MockServer::start().await;
        Mock::given(path("/v27.0/me/messages"))
            .and(body_json(json!({
                "recipient": {"id": "42"},
                "message": {"attachment": {"type": "video", "payload": {"url": "https://a.example/v.mp4?sig=1"}}}
            })))
            .respond_with(ok())
            .expect(1)
            .mount(&server)
            .await;
        let client = client(&format!("{}/v27.0", server.uri()));
        client
            .send_video("42", "https://a.example/v.mp4?sig=1")
            .await
            .unwrap();
        for bad in ["http://a.example/v.mp4", "file:///etc/passwd", "nonsense"] {
            assert!(
                !client
                    .send_video("42", bad)
                    .await
                    .unwrap_err()
                    .is_transient()
            );
        }
        assert!(!client.send_text("", "x").await.unwrap_err().is_transient());
    }

    #[tokio::test]
    async fn set_token_affects_later_calls() {
        let server = MockServer::start().await;
        Mock::given(header("authorization", "Bearer next"))
            .respond_with(ok())
            .expect(1)
            .mount(&server)
            .await;
        let client = std::sync::Arc::new(client(&server.uri()));
        let other = client.clone();
        std::thread::spawn(move || other.set_token(Secret::new("next")))
            .join()
            .unwrap();
        client.send_text("1", "x").await.unwrap();
    }

    #[tokio::test]
    async fn splits_long_text_into_ordered_messages() {
        let (server, client) = server_with(ok()).await;
        let text = "word ".repeat(500);
        client.send_text("1", &text).await.unwrap();
        let parts = sent_texts(&server).await;
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| p.len() <= MAX_MESSAGE_BYTES));
        assert_eq!(parts.join(" "), text.trim());

        client.send_text("1", " \n ").await.unwrap();
        assert_eq!(sent_texts(&server).await.len(), 3);
    }

    #[test]
    fn splitting_respects_bytes_characters_and_breaks() {
        assert!(split_message("").is_empty());
        assert_eq!(split_message(&"a".repeat(1000)).len(), 1);
        assert_eq!(
            split_message(&"a".repeat(1001)),
            ["a".repeat(1000), "a".into()]
        );

        let exact = format!("{} next", "a".repeat(1000));
        assert_eq!(split_message(&exact), ["a".repeat(1000), "next".into()]);

        let lines = format!("{}\n{} tail", "a".repeat(600), "b".repeat(600));
        assert_eq!(split_message(&lines)[0], "a".repeat(600));

        let early = format!("a\n{} {}", "b".repeat(900), "c".repeat(400));
        assert_eq!(split_message(&early)[0], format!("a\n{}", "b".repeat(900)));

        for text in [
            "é".repeat(1500),
            "च".repeat(900),
            "a".to_string() + &"🍜".repeat(700),
        ] {
            let parts = split_message(&text);
            assert!(
                parts
                    .iter()
                    .all(|p| !p.is_empty() && p.len() <= MAX_MESSAGE_BYTES)
            );
            assert_eq!(parts.concat(), text);
        }

        let endless = split_message(&"🍜 ".repeat(100_000));
        assert_eq!(endless.len(), MAX_PARTS);
        assert!(endless.iter().all(|p| p.len() <= MAX_MESSAGE_BYTES));
        assert!(endless[MAX_PARTS - 1].ends_with(CUT_MARK));
    }

    #[tokio::test]
    async fn stops_after_a_failed_part() {
        let (server, client) = server_with(ResponseTemplate::new(400)).await;
        assert!(client.send_text("1", &"a ".repeat(2000)).await.is_err());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn classifies_errors() {
        let graph = |status: u16, code: i64| {
            ResponseTemplate::new(status).set_body_json(json!({"error": {
                "message": format!("bad thing for {TOKEN} at https://x.example/m?sig=SIGNED"),
                "code": code,
                "error_subcode": 2534022,
            }}))
        };
        for (response, transient) in [
            (graph(400, 100), false),
            (graph(401, 190), false),
            (graph(403, 10), false),
            (graph(404, 803), false),
            (graph(400, 4), true),
            (graph(400, 17), true),
            (graph(400, 613), true),
            (graph(400, 80002), true),
            (graph(400, 2), true),
            (graph(429, 100), true),
            (graph(500, 100), true),
            (graph(200, 100), false),
            (graph(200, 4), true),
            (
                ResponseTemplate::new(400).set_body_json(json!({"error": {"is_transient": true}})),
                true,
            ),
            (ResponseTemplate::new(502).set_body_string("<html>"), true),
            (ResponseTemplate::new(400).set_body_string("<html>"), false),
            (
                ResponseTemplate::new(302).insert_header("location", "/x"),
                false,
            ),
        ] {
            let (_server, client) = server_with(response).await;
            let error = client.send_text("1", "x").await.unwrap_err();
            assert_eq!(error.is_transient(), transient, "{error}");
            no_token(&error);
            assert!(!error.to_string().contains("SIGNED"), "{error}");
        }
    }

    #[test]
    fn scrubbing_keeps_ordinary_text() {
        let token = Secret::new("abc123");
        assert_eq!(
            scrub("Are you sure?\nUser can't be found.", &token),
            "Are you sure? User can't be found."
        );
        assert_eq!(
            scrub("access_token=abc123 and https://a/b?exp=1&sig=2", &token),
            "access_token<redacted> and https://a/b<redacted>"
        );
        assert!(scrub(&"é".repeat(1000), &token).len() <= 300);
    }

    #[tokio::test]
    async fn an_odd_success_body_is_not_resent() {
        for response in [
            ResponseTemplate::new(200),
            ResponseTemplate::new(200).set_body_string("ok"),
            ResponseTemplate::new(200).set_body_string("x".repeat(MAX_RESPONSE_BYTES + 1)),
        ] {
            let (_server, client) = server_with(response).await;
            client.send_text("1", "x").await.unwrap();
            assert!(client.subscribe().await.is_err());
        }
    }

    #[tokio::test]
    async fn never_follows_redirects_with_the_token() {
        let target = MockServer::start().await;
        let (_server, client) = server_with(
            ResponseTemplate::new(307).insert_header("location", target.uri().as_str()),
        )
        .await;
        assert!(client.send_text("1", "x").await.is_err());
        assert!(client.refresh_token().await.is_err());
        assert!(client.account_id().await.is_err());
        assert!(target.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn network_failures_are_transient_and_hide_the_token() {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let client = client(&format!("http://127.0.0.1:{port}/v27.0"));
        for error in [
            client.refresh_token().await.map(|_| ()).unwrap_err(),
            client.account_id().await.map(|_| ()).unwrap_err(),
            client.subscribe().await.unwrap_err(),
            client.send_text("1", "x").await.unwrap_err(),
        ] {
            assert!(error.is_transient(), "{error}");
            no_token(&error);
            assert!(!format!("{error:?}").contains("refresh_access_token?"));
        }
    }

    #[tokio::test]
    async fn times_out() {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ok().set_delay(Duration::from_secs(30)))
            .mount(&server)
            .await;
        let client = Meta::with_timeout(
            &server.uri(),
            Secret::new(TOKEN),
            Duration::from_millis(200),
        )
        .unwrap();
        let error = client.refresh_token().await.unwrap_err();
        assert!(error.is_transient());
        no_token(&error);
    }

    #[tokio::test]
    async fn refreshes_the_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/refresh_access_token"))
            .and(query_param("grant_type", "ig_refresh_token"))
            .and(query_param("access_token", TOKEN))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"access_token": "NEWVALUE", "token_type": "bearer", "expires_in": 5183944}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let client = client(&format!("{}/v27.0", server.uri()));
        let token = client.refresh_token().await.unwrap();
        assert_eq!(token.access_token.expose(), "NEWVALUE");
        assert_eq!(token.expires_in_secs, 5_183_944);
        assert!(!format!("{token:?}").contains("NEWVALUE"));
    }

    #[tokio::test]
    async fn refresh_rejects_incomplete_answers() {
        for body in [
            json!({}),
            json!({"access_token": "", "expires_in": 5}),
            json!({"access_token": "t"}),
            json!({"access_token": "t", "expires_in": 0}),
        ] {
            let (_server, client) =
                server_with(ResponseTemplate::new(200).set_body_json(body)).await;
            assert!(client.refresh_token().await.is_err());
        }
    }

    #[tokio::test]
    async fn reads_the_account_id_in_both_shapes() {
        for (body, expected) in [
            (
                json!({"data": [{"user_id": "1784", "username": "bot"}]}),
                Some("1784"),
            ),
            (
                json!({"user_id": "1784", "username": "bot", "id": "9"}),
                Some("1784"),
            ),
            (
                json!({"user_id": 17841400000000001u64}),
                Some("17841400000000001"),
            ),
            (json!({"id": "9"}), None),
            (json!({"data": []}), None),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v27.0/me"))
                .and(query_param("fields", "user_id,username"))
                .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
            let got = client(&format!("{}/v27.0", server.uri()))
                .account_id()
                .await;
            assert_eq!(got.ok().as_deref(), expected);
        }
    }

    #[tokio::test]
    async fn subscribes_to_messages() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v27.0/me/subscribed_apps"))
            .and(query_param("subscribed_fields", "messages"))
            .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"success": true})))
            .expect(1)
            .mount(&server)
            .await;
        client(&format!("{}/v27.0", server.uri()))
            .subscribe()
            .await
            .unwrap();
        let (_server, client) =
            server_with(ResponseTemplate::new(200).set_body_json(json!({"success": false}))).await;
        assert!(client.subscribe().await.is_err());
    }

    #[tokio::test]
    async fn a_transient_failure_resends_only_the_part_that_failed() {
        let server = MockServer::start().await;
        let client = client(&server.uri());
        // First part accepted, second refused once, everything after accepted.
        Mock::given(wiremock::matchers::any())
            .respond_with(ok())
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .with_priority(2)
            .mount(&server)
            .await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ok())
            .with_priority(3)
            .mount(&server)
            .await;
        let text = format!("{} {}", "a".repeat(900), "b".repeat(900));
        client.send_text("1", &text).await.unwrap();
        let parts = sent_texts(&server).await;
        assert_eq!(parts, ["a".repeat(900), "b".repeat(900), "b".repeat(900)]);
    }

    #[tokio::test]
    async fn resending_is_bounded_and_never_after_an_unanswered_request() {
        let (server, down) = server_with(ResponseTemplate::new(500)).await;
        assert!(down.send_text("1", "x").await.is_err());
        assert_eq!(server.received_requests().await.unwrap().len(), 3);

        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ok().set_delay(Duration::from_secs(30)))
            .mount(&server)
            .await;
        let slow = Meta::with_timeout(
            &server.uri(),
            Secret::new(TOKEN),
            Duration::from_millis(200),
        )
        .unwrap();
        let error = slow.send_text("1", "x").await.unwrap_err();
        assert!(error.is_transient());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn messages_are_asked_for_with_the_token_alone() {
        use crate::instagram::{InboundEvent, parse_events};
        let server = MockServer::start().await;
        let answers = [
            ("/me", json!({"user_id": "999", "username": "bot"})),
            (
                "/me/conversations",
                json!({"data": [
                {"id": "aWdf_c-1=", "updated_time": "2026-01-01T10:00:00+0000"},
                {"id": "../me", "updated_time": "2026-01-01T10:00:00+0000"}]}),
            ),
            (
                "/aWdf_c-1=",
                json!({"id": "aWdf_c-1=", "messages": {"data": [
                {"id": "m3", "created_time": "2026-01-01T10:00:03+0000", "from": {"id": "111"}, "message": "momos"},
                {"id": "m2", "created_time": "2026-01-01T10:00:02+0000", "from": {"id": "999"}, "message": "Saved #1."},
                {"id": "m1", "created_time": "2026-01-01T10:00:01+0000", "from": {"id": "111"}, "message": "",
                 "shares": {"data": [{"link": "https://lookaside.fbsbx.com/ig_messaging_cdn/?asset_id=1"}]},
                 "attachments": {"data": [{"video_data": {"url": "https://lookaside.fbsbx.com/ig_messaging_cdn/?asset_id=1"}}]}}]}}),
            ),
        ];
        for (at, body) in answers {
            Mock::given(method("GET"))
                .and(path(at))
                .and(header("authorization", "Bearer t0ken"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
        }
        let client = Meta::new(&server.uri(), Secret::new("t0ken")).unwrap();
        let conversations = client.conversations(None).await.unwrap();
        assert_eq!(conversations.len(), 1, "an id that is a path is dropped");
        let listed = client.messages(&conversations[0].id).await.unwrap();
        let events: Vec<_> = listed
            .iter()
            .flat_map(|m| parse_events(m.body.to_string().as_bytes()).unwrap())
            .collect();
        // Oldest first, without the bot's own; what was shared comes once.
        let [
            InboundEvent::Media { url, sender_id, .. },
            InboundEvent::Text { text, .. },
        ] = events.as_slice()
        else {
            panic!("{events:?}");
        };
        assert!(url.as_deref().unwrap().contains("asset_id=1"));
        assert_eq!((sender_id.as_str(), text.as_str()), ("111", "momos"));
    }
}
