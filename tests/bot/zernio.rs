//! Messages by way of Zernio.

use super::*;

#[tokio::test]
async fn unsigned_messages_by_zernio_are_refused() {
    let h = on_zernio();
    let message = || from("777", "a1", Some("hi"), None);
    let forged = h.request(zernio_request(message(), "sk_other")).await;
    assert_eq!(forged.status, StatusCode::UNAUTHORIZED);
    let bare = Request::post("/webhook/zernio")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(h.request(bare).await.status, StatusCode::UNAUTHORIZED);
    let mut other = message();
    other["accountId"] = json!("another account");
    let ignored = h.request(zernio_request(other, ZERNIO_KEY)).await;
    assert_eq!(ignored.status, StatusCode::OK);
    h.app.flush_deliveries().await;
    assert!(h.messenger.take().is_empty());
    // Meta's own door is shut when it is not in use.
    assert_eq!(
        h.post("{}".into(), Some(sign("{}"))).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn messages_are_asked_for_without_a_public_address() {
    let server = MockServer::start().await;
    let h = harness_with(
        |p| {
            p.retain(|(name, _)| !name.starts_with("IG_"));
            set(p, "ZERNIO_API_KEY", ZERNIO_KEY);
            set(p, "ZERNIO_ACCOUNT_ID", "acc");
            set(p, "ZERNIO_BASE_URL", &server.uri());
        },
        |e| e,
    );
    let zernio = h.app.services.zernio.clone().unwrap();
    let show = async |updated: &str, messages: Vec<Value>| {
        server.reset().await;
        let list = json!({"data": [{"id": "c1", "updatedAt": updated}]});
        for (at, body) in [
            ("/conversations", list),
            ("/conversations/c1/messages", json!({"data": messages})),
        ] {
            Mock::given(method("GET"))
                .and(path(at))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
        }
        inbox::look(&h.app, &zernio).await.unwrap();
        h.app.flush_deliveries().await;
        let asked = server.received_requests().await.unwrap().len();
        (h.messenger.take(), asked)
    };
    let at = |time: &str, mut message: Value| {
        message["sentAt"] = json!(time);
        message
    };
    let old = at(
        "2026-01-01T10:00:00.000Z",
        from(OWNER, "old", Some("hi"), None),
    );
    let reel = at(
        "2026-01-01T11:00:00.000Z",
        from(OWNER, "r1", None, Some("best momos")),
    );
    let find = at(
        "2026-01-01T11:00:09.000Z",
        from(OWNER, "t1", Some("/find momos"), None),
    );

    // What was there before the bot was connected is left alone.
    let (said, asked) = show("2026-01-01T10:00:01.000Z", vec![old.clone()]).await;
    assert_eq!((said.len(), asked), (0, 1));
    let (said, _) = show("2026-01-01T11:00:01.000Z", vec![reel.clone(), old.clone()]).await;
    assert!(said.is_empty(), "{said:?}");
    h.work().await;
    assert_eq!(h.total(), 1);
    // Newest first, as Zernio lists them; what was handled is not handled again.
    let all = || vec![find.clone(), reel.clone(), old.clone()];
    let (said, _) = show("2026-01-01T11:00:10.000Z", all()).await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("\n1. "), "{said:?}");
    // Nothing changed, so the messages are not read.
    assert_eq!(show("2026-01-01T11:00:10.000Z", all()).await, (vec![], 1));
    // Taken back.
    let mut gone = all();
    gone[1]["isDeleted"] = json!(true);
    show("2026-01-01T11:05:00.000Z", gone).await;
    assert_eq!(h.total(), 0);
}

/// A bot that asks Zernio, and the server it asks.
async fn asking() -> (Harness, Arc<Zernio>, MockServer) {
    let server = MockServer::start().await;
    let h = harness_with(
        |p| {
            p.retain(|(name, _)| !name.starts_with("IG_"));
            set(p, "ZERNIO_API_KEY", ZERNIO_KEY);
            set(p, "ZERNIO_ACCOUNT_ID", "acc");
            set(p, "ZERNIO_BASE_URL", &server.uri());
        },
        |e| e,
    );
    h.app.db.kv_set("zernio:start", "2026-01-01").unwrap();
    let zernio = h.app.services.zernio.clone().unwrap();
    (h, zernio, server)
}

fn chat(id: &str, person: &str, updated_at: &str) -> Value {
    json!({ "id": id, "participantId": person, "updatedAt": updated_at })
}

async fn answers(server: &MockServer, at: &str, status: u16, body: Value) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(server)
        .await;
}

fn hello_at(sender: &str, id: &str, sent_at: &str) -> Value {
    let mut message = from(sender, id, Some("hi"), None);
    message["sentAt"] = json!(sent_at);
    json!({ "data": [message] })
}

#[tokio::test]
async fn spam_from_strangers_costs_no_requests() {
    let (h, zernio, server) = asking().await;
    let mut said = 0;
    for second in 1..=5 {
        server.reset().await;
        let at = format!("2026-01-02T10:00:0{second}.000Z");
        let chats = json!({ "data": [chat("c1", "888", &at)] });
        answers(&server, "/conversations", 200, chats).await;
        let messages = hello_at("888", &format!("m{second}"), &at);
        answers(&server, "/conversations/c1/messages", 200, messages).await;
        inbox::look(&h.app, &zernio).await.unwrap();
        h.app.flush_deliveries().await;
        said += h.messenger.take().len();
        let asked = server.received_requests().await.unwrap().len();
        assert_eq!(asked, if second == 1 { 2 } else { 1 }, "message {second}");
    }
    assert_eq!(said, 0);
}

#[tokio::test]
async fn a_conversation_that_fails_does_not_stop_the_others() {
    let (h, zernio, server) = asking().await;
    let at = "2026-01-02T10:00:00.000Z";
    let chats = json!({ "data": [chat("bad", "888", at), chat("good", OWNER, at)] });
    answers(&server, "/conversations", 200, chats).await;
    answers(&server, "/conversations/bad/messages", 404, json!({})).await;
    let messages = hello_at(OWNER, "m1", at);
    answers(&server, "/conversations/good/messages", 200, messages).await;
    inbox::look(&h.app, &zernio).await.unwrap();
    h.app.flush_deliveries().await;
    assert_eq!(h.messenger.take().len(), 1);
    // Left alone until something changes in it.
    inbox::look(&h.app, &zernio).await.unwrap();
    let asked = server.received_requests().await.unwrap();
    let bad = asked.iter().filter(|r| r.url.path().contains("bad"));
    assert_eq!(bad.count(), 1);
}

#[tokio::test]
async fn every_chat_that_changed_is_found_after_a_pause() {
    let (h, zernio, server) = asking().await;
    let old = "2025-12-31T10:00:00.000Z";
    let new = "2026-01-02T10:00:00.000Z";
    let mut first = json!({ "data": [chat("c1", OWNER, new)] });
    first["pagination"] = json!({ "nextCursor": "two" });
    let mut second = json!({ "data": [chat("c2", OWNER, new), chat("c3", OWNER, old)] });
    second["pagination"] = json!({ "nextCursor": "three" });
    Mock::given(path("/conversations"))
        .and(query_param("cursor", "two"))
        .respond_with(ResponseTemplate::new(200).set_body_json(second))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/conversations"))
        .and(query_param_is_missing("cursor"))
        .respond_with(ResponseTemplate::new(200).set_body_json(first))
        .mount(&server)
        .await;
    for (id, message) in [("c1", "m1"), ("c2", "m2")] {
        let at = format!("/conversations/{id}/messages");
        answers(&server, &at, 200, hello_at(OWNER, message, new)).await;
    }
    inbox::look(&h.app, &zernio).await.unwrap();
    h.app.flush_deliveries().await;
    assert_eq!(h.messenger.take().len(), 2);
    // Once that is done, one page is enough.
    inbox::look(&h.app, &zernio).await.unwrap();
}
