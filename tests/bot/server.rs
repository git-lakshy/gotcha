//! Deliveries by Meta, and its access token.

use super::*;

#[tokio::test]
async fn unsigned_or_oversized_webhooks_are_refused() {
    let h = harness();
    let body = payload(OWNER, reel("m1", "1", "x"));
    let wrong = format!("sha256={}", "0".repeat(64));
    for signature in [
        None,
        Some(wrong),
        Some(sign("something else")),
        Some("nonsense".into()),
    ] {
        assert_eq!(
            h.post(body.clone(), signature).await,
            StatusCode::UNAUTHORIZED
        );
    }
    let huge = "x".repeat(web::MAX_WEBHOOK_BYTES + 1);
    let signature = sign(&huge);
    assert_eq!(
        h.post(huge, Some(signature)).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(h.total(), 0);
    assert!(h.messenger.take().is_empty());
}

#[tokio::test]
async fn verification_handshake() {
    let h = harness();
    let ask = |token: &str| {
        format!("/webhook?hub.mode=subscribe&hub.verify_token={token}&hub.challenge=12345")
    };
    let ok = h.ask("GET", &ask(VERIFY_TOKEN)).await;
    assert_eq!(ok.status, StatusCode::OK);
    assert_eq!(ok.text(), "12345");
    assert!(
        ok.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
    assert_eq!(
        h.ask("GET", &ask("wrong")).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(h.ask("GET", "/webhook").await.status, StatusCode::FORBIDDEN);
    assert_eq!(h.ask("GET", "/health").await.status, StatusCode::OK);
}

#[tokio::test]
async fn webhook_is_off_without_instagram() {
    let h = harness_with(|pairs| pairs.retain(|(k, _)| !k.starts_with("IG_")), |e| e);
    let status = h.ask("GET", "/webhook?hub.mode=subscribe").await.status;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        h.post("{}".into(), Some(sign("{}"))).await,
        StatusCode::NOT_FOUND
    );
}

#[derive(Default)]
struct FakeRefresher {
    fail: bool,
    adopted: Mutex<Vec<String>>,
}

#[async_trait]
impl TokenRefresher for FakeRefresher {
    async fn refresh(&self) -> Result<RefreshedToken, StageError> {
        if self.fail {
            return Err(StageError::transient(std::io::Error::other("down")));
        }
        Ok(RefreshedToken {
            access_token: Secret::new("refreshed-token"),
            expires_in_secs: 60 * 86_400,
        })
    }
    fn adopt(&self, token: Secret) {
        self.adopted.lock().unwrap().push(token.expose().into());
    }
}

#[tokio::test]
async fn the_token_is_refreshed_and_kept_until_env_changes() {
    let h = harness();
    let db = &h.app.db;
    let env = Secret::new("test-access-token");
    let start = now();
    assert_eq!(
        token::startup_token(db, &env, start).unwrap().expose(),
        "test-access-token"
    );

    let client = FakeRefresher::default();
    token::refresh_if_due(&h.app, &client, start + 3600)
        .await
        .unwrap();
    assert!(client.adopted.lock().unwrap().is_empty(), "too young");
    token::refresh_if_due(&h.app, &client, start + 90_000)
        .await
        .unwrap();
    assert_eq!(*client.adopted.lock().unwrap(), ["refreshed-token"]);
    token::refresh_if_due(&h.app, &client, start + 90_000 + 86_400)
        .await
        .unwrap();
    assert_eq!(client.adopted.lock().unwrap().len(), 1, "weekly, not daily");

    assert_eq!(
        token::startup_token(db, &env, start).unwrap().expose(),
        "refreshed-token"
    );
    // `.env` is edited and a second process starts with the new token.
    let replaced = Secret::new("new-env-token");
    assert_eq!(
        token::startup_token(db, &replaced, start).unwrap().expose(),
        "new-env-token"
    );

    let broken = FakeRefresher {
        fail: true,
        ..Default::default()
    };
    token::refresh_if_due(&h.app, &broken, start + 2 * 86_400)
        .await
        .unwrap();
    // The first process still runs; its refresh must not undo the replacement.
    token::refresh_if_due(&h.app, &client, start + 30 * 86_400)
        .await
        .unwrap();
    assert_eq!(client.adopted.lock().unwrap().len(), 1);
    assert_eq!(
        token::startup_token(db, &replaced, start).unwrap().expose(),
        "new-env-token"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_unsigned_requests_do_not_block_webhooks() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let h = harness();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(web::serve(h.app.clone(), listener, std::future::pending()));
    let forged = format!("sha256={}", "0".repeat(64));
    let mut held = Vec::new();
    for i in 0..80 {
        let mut socket = tokio::net::TcpStream::connect(address).await.unwrap();
        // With and without a signature header, the body never arrives.
        let header = if i % 2 == 0 {
            format!("x-hub-signature-256: {forged}\r\n")
        } else {
            String::new()
        };
        let request =
            format!("POST /webhook HTTP/1.1\r\nhost: x\r\n{header}content-length: 1000\r\n\r\nx");
        socket.write_all(request.as_bytes()).await.unwrap();
        held.push(socket);
    }
    // Twice as many signed-looking ones, to fill the old limit for certain.
    for _ in 0..80 {
        let mut socket = tokio::net::TcpStream::connect(address).await.unwrap();
        let request = format!(
            "POST /webhook HTTP/1.1\r\nhost: x\r\nx-hub-signature-256: {forged}\r\ncontent-length: 1000\r\n\r\nx"
        );
        socket.write_all(request.as_bytes()).await.unwrap();
        held.push(socket);
    }
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let body = payload(OWNER, json!({ "mid": "m1", "text": "help" }));
    let mut socket = tokio::net::TcpStream::connect(address).await.unwrap();
    let request = format!(
        "POST /webhook HTTP/1.1\r\nhost: x\r\nx-hub-signature-256: {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        sign(&body),
        body.len()
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut answer = [0; 64];
    let read = tokio::time::timeout(std::time::Duration::from_secs(3), socket.read(&mut answer))
        .await
        .expect("an answer")
        .unwrap();
    assert!(
        answer[..read].starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&answer[..read])
    );
}
