//! Signature check and payload parsing.
//!
//! The body is walked as loose JSON instead of being deserialized into structs:
//! a field of an unexpected shape must only lose itself, never the rest of the
//! batch.

use std::borrow::Cow;

use anyhow::{Context, bail};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Map, Value};
use sha2::Sha256;

use crate::types::truncate;

/// Meta batches at most 1000 updates into one delivery.
const MAX_EVENTS: usize = 1000;
const MAX_ATTACHMENTS: usize = 20;
/// Account ids are about 17 digits.
const MAX_ACCOUNT_ID_BYTES: usize = 64;
const MAX_MESSAGE_ID_BYTES: usize = 1024;
/// A message is at most 1000 characters, so this never cuts a real one.
const MAX_TEXT_BYTES: usize = 4 * 1024;
/// Captions are at most 2200 characters.
const MAX_TITLE_BYTES: usize = 10 * 1024;
const MAX_URL_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentKind {
    /// `ig_reel` or `reel`.
    Reel,
    /// `ig_post`, `post` or the legacy `share`.
    Post,
    /// A video file sent directly.
    Video,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundEvent {
    Media {
        sender_id: String,
        recipient_id: String,
        message_id: String,
        /// Position among this message's attachments.
        index: u32,
        kind: AttachmentKind,
        url: Option<String>,
        /// The reel's caption, if Instagram sent one.
        title: Option<String>,
        reel_video_id: Option<String>,
        /// Text sent in the same message.
        note: Option<String>,
    },
    Text {
        sender_id: String,
        recipient_id: String,
        message_id: String,
        text: String,
    },
    /// The sender unsent a message.
    Deleted {
        sender_id: String,
        recipient_id: String,
        message_id: String,
    },
    /// A message of a kind Instagram would not deliver.
    Unsupported {
        sender_id: String,
        recipient_id: String,
        message_id: String,
    },
}

/// Checks `X-Hub-Signature-256` (`sha256=<hex>`) over the raw body in constant time.
pub fn verify_signature(app_secret: &[u8], header: Option<&str>, body: &[u8]) -> bool {
    // An empty key would let anyone sign.
    if app_secret.is_empty() {
        return false;
    }
    let Some(signature) = header
        .and_then(|h| h.strip_prefix("sha256="))
        .and_then(|h| hex::decode(h).ok())
    else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(app_secret) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&signature).is_ok()
}

/// Extracts events from `entry[].messaging[]` and `entry[].changes[]` (field `messages`).
/// Echoes and unrelated event types are skipped; unknown fields are ignored.
/// Errors only when the body is not a webhook payload at all.
pub fn parse_events(body: &[u8]) -> anyhow::Result<Vec<InboundEvent>> {
    let root: Value = serde_json::from_slice(body).context("webhook body is not JSON")?;
    let Some(entries) = root.get("entry").and_then(Value::as_array) else {
        bail!("webhook body has no entry list");
    };
    let mut events = Vec::new();
    // Another product's webhook (page, user, ...) is valid but not for us.
    if root
        .get("object")
        .and_then(Value::as_str)
        .is_some_and(|o| o != "instagram")
    {
        return Ok(events);
    }

    for entry in entries {
        let messaging = list(entry, "messaging").iter();
        // The dashboard's test button uses this shape.
        let changes = list(entry, "changes")
            .iter()
            .filter(|c| c.get("field").and_then(Value::as_str) == Some("messages"))
            .filter_map(|c| c.get("value"));
        for item in messaging.chain(changes) {
            parse_message(item, &mut events);
            if events.len() >= MAX_EVENTS {
                events.truncate(MAX_EVENTS);
                tracing::warn!("webhook delivery hit the event limit");
                return Ok(events);
            }
        }
    }
    Ok(events)
}

/// The body without the messages of senders who are not `allowed`, for storing.
/// Unchanged if there are none, or if it is not JSON.
pub fn only_senders(body: &[u8], allowed: impl Fn(&str) -> bool) -> Cow<'_, [u8]> {
    let Ok(mut root) = serde_json::from_slice::<Value>(body) else {
        return Cow::Borrowed(body);
    };
    let keep = |item: &Value| {
        item.get("sender")
            .and_then(|s| s.get("id"))
            .and_then(|id| identifier(id, MAX_ACCOUNT_ID_BYTES))
            .is_some_and(|id| allowed(&id))
    };
    let mut removed = false;
    let entries = root.get_mut("entry").and_then(Value::as_array_mut);
    for entry in entries.into_iter().flatten() {
        for key in ["messaging", "changes"] {
            let Some(items) = entry.get_mut(key).and_then(Value::as_array_mut) else {
                continue;
            };
            let before = items.len();
            items.retain(|item| match key {
                "changes" => item.get("value").is_some_and(keep),
                _ => keep(item),
            });
            removed |= items.len() != before;
        }
    }
    if removed {
        Cow::Owned(root.to_string().into_bytes())
    } else {
        Cow::Borrowed(body)
    }
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Appends the events of one `{sender, recipient, message}` object, if any.
fn parse_message(item: &Value, events: &mut Vec<InboundEvent>) {
    // Reactions, read receipts and postbacks have no `message`.
    let Some(message) = item.get("message").and_then(Value::as_object) else {
        return;
    };
    let flag = |key: &str| message.get(key).and_then(Value::as_bool) == Some(true);
    // Acting on our own messages would make the bot answer itself forever.
    if flag("is_echo") || flag("is_self") {
        return;
    }
    let account = |key: &str| {
        item.get(key)
            .and_then(|a| a.get("id"))
            .and_then(|id| identifier(id, MAX_ACCOUNT_ID_BYTES))
    };
    let (Some(sender_id), Some(recipient_id), Some(message_id)) = (
        account("sender"),
        account("recipient"),
        message
            .get("mid")
            .and_then(|id| identifier(id, MAX_MESSAGE_ID_BYTES)),
    ) else {
        tracing::debug!("skipping a message without usable ids");
        return;
    };

    if flag("is_deleted") {
        events.push(InboundEvent::Deleted {
            sender_id,
            recipient_id,
            message_id,
        });
        return;
    }
    if flag("is_unsupported") {
        events.push(InboundEvent::Unsupported {
            sender_id,
            recipient_id,
            message_id,
        });
        return;
    }

    let text = string(message, "text")
        .map(|t| truncate(t.trim(), MAX_TEXT_BYTES))
        .filter(|t| !t.is_empty())
        .map(str::to_owned);

    let attachments = message
        .get("attachments")
        .and_then(Value::as_array)
        .map_or(&[] as &[Value], Vec::as_slice);
    let before = events.len();
    for (index, attachment) in (0u32..).zip(attachments.iter().take(MAX_ATTACHMENTS)) {
        let kind = match attachment.get("type").and_then(Value::as_str) {
            Some("ig_reel" | "reel") => AttachmentKind::Reel,
            Some("ig_post" | "post" | "share") => AttachmentKind::Post,
            Some("video") => AttachmentKind::Video,
            _ => continue,
        };
        let payload = attachment.get("payload").and_then(Value::as_object);
        let field = |key: &str| payload.and_then(|p| string(p, key));
        events.push(InboundEvent::Media {
            sender_id: sender_id.clone(),
            recipient_id: recipient_id.clone(),
            message_id: message_id.clone(),
            index,
            kind,
            // A cut-off URL would point somewhere else, so drop it instead.
            url: field("url")
                .filter(|u| !u.is_empty() && u.len() <= MAX_URL_BYTES)
                .map(str::to_owned),
            title: field("title")
                .map(|t| truncate(t, MAX_TITLE_BYTES))
                .filter(|t| !t.trim().is_empty())
                .map(str::to_owned),
            reel_video_id: payload
                .and_then(|p| p.get("reel_video_id"))
                .and_then(|id| identifier(id, MAX_ACCOUNT_ID_BYTES)),
            note: text.clone(),
        });
    }
    if events.len() > before {
        return;
    }
    events.push(match text {
        Some(text) => InboundEvent::Text {
            sender_id,
            recipient_id,
            message_id,
            text,
        },
        None => InboundEvent::Unsupported {
            sender_id,
            recipient_id,
            message_id,
        },
    });
}

fn string<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

/// An id sent as a string or a whole number. Numbers that do not fit in 64 bits
/// were parsed as floating point and have lost digits, so they are refused.
/// Ids are never shortened: a cut id would match the wrong message.
fn identifier(value: &Value, max_bytes: usize) -> Option<String> {
    match value {
        Value::String(s) => {
            (!s.is_empty() && s.len() <= max_bytes && s.bytes().all(|b| b.is_ascii_graphic()))
                .then(|| s.clone())
        }
        Value::Number(n) => n.as_u64().map(|n| n.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn sign(secret: &[u8], body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
        mac.update(body);
        format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
    }

    fn item(message: Value) -> Value {
        json!({"sender": {"id": "111"}, "recipient": {"id": "222"}, "timestamp": 1, "message": message})
    }

    fn payload(items: Vec<Value>) -> Vec<u8> {
        json!({"object": "instagram", "entry": [{"id": "222", "time": 1, "messaging": items}]})
            .to_string()
            .into_bytes()
    }

    fn parse_one(message: Value) -> Vec<InboundEvent> {
        parse_events(&payload(vec![item(message)])).unwrap()
    }

    fn ids() -> (String, String, String) {
        ("111".into(), "222".into(), "m1".into())
    }

    #[test]
    fn accepts_a_correct_signature() {
        // RFC 4231 test case 2.
        assert!(verify_signature(
            b"Jefe",
            Some("sha256=5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"),
            b"what do ya want for nothing?"
        ));
        let header = sign(b"secret", b"body");
        assert!(verify_signature(b"secret", Some(&header), b"body"));
        let upper = format!("sha256={}", header[7..].to_uppercase());
        assert!(verify_signature(b"secret", Some(&upper), b"body"));
    }

    #[test]
    fn rejects_bad_signatures() {
        let good = sign(b"secret", b"body");
        assert!(!verify_signature(b"secret", None, b"body"));
        assert!(!verify_signature(b"other", Some(&good), b"body"));
        assert!(!verify_signature(b"secret", Some(&good), b"body "));
        assert!(!verify_signature(b"", Some(&sign(b"", b"body")), b"body"));
        for header in [
            "",
            "sha256=",
            "sha256=zz",
            "sha256=abc",
            &good[7..],
            &good[..good.len() - 2],
            &format!("{good}00"),
            &format!("{good} "),
            &good.replace("sha256=", "sha1="),
        ] {
            assert!(
                !verify_signature(b"secret", Some(header), b"body"),
                "{header}"
            );
        }
    }

    #[test]
    fn parses_a_shared_reel_with_note() {
        let events = parse_one(json!({
            "mid": "m1",
            "text": "  try this चाउमीन 🍜  ",
            "attachments": [{"type": "ig_reel", "payload": {
                "url": "https://lookaside.fbsbx.com/x?sig=1",
                "title": "Best chowmein",
                "reel_video_id": 17912345678901234u64,
            }}],
            "reply_to": {"mid": "m0"},
            "unknown": [1, 2],
        }));
        let (sender_id, recipient_id, message_id) = ids();
        assert_eq!(
            events,
            [InboundEvent::Media {
                sender_id,
                recipient_id,
                message_id,
                index: 0,
                kind: AttachmentKind::Reel,
                url: Some("https://lookaside.fbsbx.com/x?sig=1".into()),
                title: Some("Best chowmein".into()),
                reel_video_id: Some("17912345678901234".into()),
                note: Some("try this चाउमीन 🍜".into()),
            }]
        );
    }

    #[test]
    fn maps_attachment_types_and_keeps_positions() {
        let types = [
            "image",
            "ig_reel",
            "reel",
            "ig_post",
            "post",
            "share",
            "video",
            "audio",
            "story_mention",
            "ig_story",
            "ephemeral",
            "file",
            "fallback",
            "new_thing",
        ];
        let attachments: Vec<Value> = types.iter().map(|t| json!({"type": t})).collect();
        let events = parse_one(json!({"mid": "m1", "attachments": attachments}));
        let got: Vec<(u32, AttachmentKind)> = events
            .iter()
            .map(|e| match e {
                InboundEvent::Media {
                    index,
                    kind,
                    url: None,
                    note: None,
                    ..
                } => (*index, *kind),
                other => panic!("{other:?}"),
            })
            .collect();
        use AttachmentKind::{Post, Reel, Video};
        assert_eq!(
            got,
            [
                (1, Reel),
                (2, Reel),
                (3, Post),
                (4, Post),
                (5, Post),
                (6, Video)
            ]
        );
    }

    #[test]
    fn reel_ids_keep_every_digit() {
        let id_of = |raw: &str| {
            let body = format!(
                r#"{{"object":"instagram","entry":[{{"messaging":[{{"sender":{{"id":"1"}},"recipient":{{"id":"2"}},"message":{{"mid":"m","attachments":[{{"type":"ig_reel","payload":{{"reel_video_id":{raw}}}}}]}}}}]}}]}}"#
            );
            match parse_events(body.as_bytes()).unwrap().remove(0) {
                InboundEvent::Media { reel_video_id, .. } => reel_video_id,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(
            id_of("18446744073709551615").unwrap(),
            "18446744073709551615"
        );
        assert_eq!(
            id_of("\"99999999999999999999999\"").unwrap(),
            "99999999999999999999999"
        );
        assert_eq!(id_of("9007199254740993").unwrap(), "9007199254740993");
        for lossy in [
            "99999999999999999999999",
            "1.5",
            "1e3",
            "-4",
            "null",
            "{}",
            "\"a b\"",
        ] {
            assert_eq!(id_of(lossy), None, "{lossy}");
        }
    }

    #[test]
    fn text_deleted_and_unsupported() {
        let (sender_id, recipient_id, message_id) = ids();
        assert_eq!(
            parse_one(json!({"mid": "m1", "text": "chowmein"})),
            [InboundEvent::Text {
                sender_id: sender_id.clone(),
                recipient_id: recipient_id.clone(),
                message_id: message_id.clone(),
                text: "chowmein".into(),
            }]
        );
        assert_eq!(
            parse_one(json!({"mid": "m1", "is_deleted": true})),
            [InboundEvent::Deleted {
                sender_id: sender_id.clone(),
                recipient_id: recipient_id.clone(),
                message_id: message_id.clone(),
            }]
        );
        let unsupported = [InboundEvent::Unsupported {
            sender_id,
            recipient_id,
            message_id,
        }];
        for message in [
            json!({"mid": "m1", "is_unsupported": true, "text": "x"}),
            json!({"mid": "m1"}),
            json!({"mid": "m1", "text": "   "}),
            json!({"mid": "m1", "text": 5}),
            json!({"mid": "m1", "attachments": [{"type": "image"}, {"type": "ephemeral"}]}),
            json!({"mid": "m1", "attachments": "nope"}),
        ] {
            assert_eq!(parse_one(message.clone()), unsupported, "{message}");
        }
        assert!(matches!(
            parse_one(json!({"mid": "m1", "text": "look", "attachments": [{"type": "image"}]}))[..],
            [InboundEvent::Text { .. }]
        ));
    }

    #[test]
    fn skips_echoes_and_other_events() {
        assert!(parse_one(json!({"mid": "m1", "text": "x", "is_echo": true})).is_empty());
        assert!(parse_one(json!({"mid": "m1", "text": "x", "is_self": true})).is_empty());
        assert!(parse_one(json!({"mid": "m1", "is_echo": true, "is_deleted": true})).is_empty());
        let others = vec![
            json!({"sender": {"id": "1"}, "recipient": {"id": "2"}, "read": {"mid": "m"}}),
            json!({"sender": {"id": "1"}, "recipient": {"id": "2"}, "reaction": {"mid": "m"}}),
        ];
        assert!(parse_events(&payload(others)).unwrap().is_empty());
    }

    #[test]
    fn one_bad_item_does_not_lose_the_others() {
        let good = |mid: &str| item(json!({"mid": mid, "text": "hi"}));
        let body = json!({"object": "instagram", "entry": [
            42,
            {"messaging": "not a list"},
            {"messaging": [
                good("a"),
                null,
                [],
                {"message": {"mid": "no-people", "text": "x"}},
                {"sender": {"id": ""}, "recipient": {"id": "2"}, "message": {"mid": "m", "text": "x"}},
                {"sender": {"id": "1"}, "message": {"mid": "m", "text": "x"}},
                item(json!({"text": "no mid"})),
                item(json!({"mid": "x".repeat(MAX_MESSAGE_ID_BYTES + 1), "text": "x"})),
                item(json!("not an object")),
                item(json!({"mid": "b", "attachments": [null, 7, {"payload": 1}, {"type": "reel", "payload": "bad"}]})),
                good("c"),
            ]},
            {"changes": [{"field": "messages", "value": 3}, {"field": "comments", "value": good("no")}]},
            {"changes": [{"field": "messages", "value": good("d")}]},
        ]})
        .to_string();
        let seen: Vec<String> = parse_events(body.as_bytes())
            .unwrap()
            .into_iter()
            .map(|e| match e {
                InboundEvent::Text { message_id, .. } => message_id,
                InboundEvent::Media {
                    message_id, index, ..
                } => format!("{message_id}#{index}"),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(seen, ["a", "b#3", "c", "d"]);
    }

    #[test]
    fn errors_only_for_non_webhooks() {
        for body in [
            "",
            "nope",
            "[]",
            "{}",
            "null",
            r#"{"entry":{}}"#,
            "{\"entry\":[",
        ] {
            assert!(parse_events(body.as_bytes()).is_err(), "{body}");
        }
        assert!(
            parse_events(br#"{"object":"instagram","entry":[]}"#)
                .unwrap()
                .is_empty()
        );
        assert!(
            parse_events(br#"{"object":"page","entry":[{"messaging":[{}]}]}"#)
                .unwrap()
                .is_empty()
        );
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        assert!(parse_events(deep.as_bytes()).is_err());
    }

    #[test]
    fn bounds_counts_and_lengths() {
        let events = parse_one(json!({
            "mid": "m1",
            "text": "é".repeat(MAX_TEXT_BYTES),
            "attachments": vec![json!({"type": "reel", "payload": {
                "title": "🍜".repeat(MAX_TITLE_BYTES),
                "url": format!("https://x/{}", "a".repeat(MAX_URL_BYTES)),
            }}); MAX_ATTACHMENTS + 5],
        }));
        assert_eq!(events.len(), MAX_ATTACHMENTS);
        let InboundEvent::Media {
            url, title, note, ..
        } = &events[0]
        else {
            panic!("expected media");
        };
        assert_eq!(*url, None);
        assert_eq!(title.as_ref().unwrap().len(), MAX_TITLE_BYTES);
        assert_eq!(note.as_ref().unwrap().len(), MAX_TEXT_BYTES);

        let many =
            vec![item(json!({"mid": "m", "attachments": vec![json!({"type": "reel"}); 3]})); 500];
        assert_eq!(parse_events(&payload(many)).unwrap().len(), MAX_EVENTS);
    }

    #[test]
    fn numeric_account_ids_are_accepted() {
        let body = payload(vec![json!({
            "sender": {"id": 12334}, "recipient": {"id": 23245},
            "message": {"mid": "m1", "text": "hi"}
        })]);
        assert!(matches!(
            &parse_events(&body).unwrap()[..],
            [InboundEvent::Text { sender_id, recipient_id, .. }]
                if sender_id == "12334" && recipient_id == "23245"
        ));
    }
}
