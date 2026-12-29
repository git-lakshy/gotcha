//! The whole path with the real database, search, webhook parsing and ffmpeg.
//! Only the network is faked: Instagram (both ways) and the media download.

use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, query_param, query_param_is_missing},
};

use reel_bot::{
    app::{
        App, Services,
        background::{self, TokenRefresher},
        files, inbox, server, worker,
    },
    config::{Config, LlmProvider, Secret},
    db::Db,
    download::{Downloaded, Fetcher, MediaType},
    error::StageError,
    geocode::Geocoder,
    instagram::{
        Card, Messenger,
        meta::RefreshedToken,
        public::{LinkOpener, Opened},
        zernio::Zernio,
    },
    models::{
        Extractor, build_extractor,
        routes::Route,
        speech::{NoTranscriber, Transcriber},
    },
    types::{Category, ExtractedPlace, Extraction, ExtractionInput, ReelStatus, now},
    waitlist::Waitlist,
};

const APP_SECRET: &str = "test-app-secret";
const VERIFY_TOKEN: &str = "test-verify-token";
const API_TOKEN: &str = "test-api-token-0123456789abcdef0123";
const OWNER: &str = "111";
const ACCOUNT: &str = "999";

#[derive(Default)]
struct FakeMessenger {
    texts: Mutex<Vec<(String, String)>>,
    videos: Mutex<Vec<(String, String)>>,
    cards: Mutex<Vec<Card>>,
    failing: Mutex<bool>,
}

impl FakeMessenger {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.texts.lock().unwrap())
            .into_iter()
            .map(|(_, text)| text)
            .collect()
    }
}

#[async_trait]
impl Messenger for FakeMessenger {
    async fn send_text(&self, to: &str, text: &str) -> Result<(), StageError> {
        assert!(text.len() <= 1000, "too long for one message: {text}");
        if *self.failing.lock().unwrap() {
            return Err(StageError::transient(std::io::Error::other("offline")));
        }
        self.texts.lock().unwrap().push((to.into(), text.into()));
        Ok(())
    }
    async fn send_video(&self, to: &str, url: &str) -> Result<(), StageError> {
        self.videos.lock().unwrap().push((to.into(), url.into()));
        Ok(())
    }
    async fn send_cards(&self, _to: &str, cards: &[Card], _more: bool) -> Result<(), StageError> {
        *self.cards.lock().unwrap() = cards.to_vec();
        Ok(())
    }
}

/// Serves a small generated video, after any failures that were queued.
struct FakeFetcher {
    video: PathBuf,
    /// Served instead of the video when set.
    picture: Mutex<Option<PathBuf>>,
    urls: Mutex<Vec<String>>,
    failures: Mutex<VecDeque<StageError>>,
    /// Run once, during the next download.
    during: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[async_trait]
impl Fetcher for FakeFetcher {
    async fn fetch(&self, url: &str, dest: &Path) -> Result<Downloaded, StageError> {
        self.urls.lock().unwrap().push(url.into());
        let hook = self.during.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
        if let Some(error) = self.failures.lock().unwrap().pop_front() {
            return Err(error);
        }
        let picture = self.picture.lock().unwrap().clone();
        let (source, media_type) = match &picture {
            Some(path) => (path, MediaType::Image),
            None => (&self.video, MediaType::Video),
        };
        std::fs::copy(source, dest).map_err(StageError::transient)?;
        Ok(Downloaded { media_type })
    }
}

/// Answers what it was told to, then that every post is gone.
#[derive(Default)]
struct FakeOpener {
    answers: Mutex<VecDeque<Result<Opened, StageError>>>,
    links: Mutex<Vec<String>>,
}

#[async_trait]
impl LinkOpener for FakeOpener {
    async fn open(&self, link: &str) -> Result<Opened, StageError> {
        self.links.lock().unwrap().push(link.into());
        let answer = self.answers.lock().unwrap().pop_front();
        answer.unwrap_or_else(|| Err(StageError::permanent(std::io::Error::other("gone"))))
    }

    async fn cover(&self, link: &str) -> Option<String> {
        let host = if link.ends_with("/R2/") {
            "evil.example"
        } else {
            "x.fbcdn.net"
        };
        Some(format!("https://{host}/cover.jpg"))
    }
}

struct PanicsOnce {
    panicked: Mutex<bool>,
    inner: Arc<dyn Extractor>,
}

#[async_trait]
impl Extractor for PanicsOnce {
    async fn extract(&self, input: ExtractionInput<'_>) -> Result<Extraction, StageError> {
        let first = !std::mem::replace(&mut *self.panicked.lock().unwrap(), true);
        assert!(!first, "deliberate panic inside a job");
        self.inner.extract(input).await
    }
}

fn make_video(path: &Path) {
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=2:size=320x568:rate=15",
        ])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=2"])
        .args([
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(path)
        .status()
        .expect("ffmpeg must be installed");
    assert!(status.success());
}

struct Harness {
    app: Arc<App>,
    router: Router,
    messenger: Arc<FakeMessenger>,
    fetcher: Arc<FakeFetcher>,
    opener: Arc<FakeOpener>,
    dir: TempDir,
}

fn settings(data: &Path) -> Vec<(&'static str, String)> {
    vec![
        ("DATA_DIR", data.display().to_string()),
        ("IG_APP_SECRET", APP_SECRET.into()),
        ("IG_VERIFY_TOKEN", VERIFY_TOKEN.into()),
        ("IG_ACCESS_TOKEN", "test-access-token".into()),
        ("IG_ACCOUNT_ID", ACCOUNT.into()),
        ("ALLOWED_SENDER_IDS", OWNER.into()),
        ("PUBLIC_BASE_URL", "https://bot.example".into()),
        ("API_TOKEN", API_TOKEN.into()),
        ("LLM_PROVIDER", "heuristic".into()),
        ("GEOCODER", "false".into()),
        ("OPEN_LINKS", "false".into()),
    ]
}

fn harness_with(
    change: impl Fn(&mut Vec<(&'static str, String)>),
    wrap: impl Fn(Arc<dyn Extractor>) -> Arc<dyn Extractor>,
) -> Harness {
    build_harness(change, wrap, Arc::new(NoTranscriber))
}

fn build_harness(
    change: impl Fn(&mut Vec<(&'static str, String)>),
    wrap: impl Fn(Arc<dyn Extractor>) -> Arc<dyn Extractor>,
    transcriber: Arc<dyn Transcriber>,
) -> Harness {
    harness_on(change, |rules| {
        vec![Route::new("test", wrap(rules), transcriber.clone())]
    })
}

/// With these models side by side. They are given the keyword rules to build on.
fn harness_on(
    change: impl Fn(&mut Vec<(&'static str, String)>),
    routes: impl Fn(Arc<dyn Extractor>) -> Vec<Route>,
) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let mut pairs = settings(&data);
    change(&mut pairs);
    let config = Config::from_lookup(|k| {
        pairs
            .iter()
            .find(|(name, _)| *name == k)
            .map(|(_, v)| v.clone())
    })
    .unwrap();
    files::prepare_data_dir(&data).unwrap();
    let db = Db::open(&data.join("reel-bot.db")).unwrap();
    let video = dir.path().join("source.mp4");
    make_video(&video);
    let messenger = Arc::new(FakeMessenger::default());
    let fetcher = Arc::new(FakeFetcher {
        video,
        picture: Mutex::default(),
        urls: Mutex::default(),
        failures: Mutex::default(),
        during: Mutex::default(),
    });
    let opener = Arc::new(FakeOpener::default());
    let rules = || build_extractor(&LlmProvider::Heuristic, &config).unwrap();
    let services = Services {
        opener: config
            .open_links
            .then(|| opener.clone() as Arc<dyn LinkOpener>),
        messenger: Some(messenger.clone()),
        zernio: config
            .zernio
            .as_ref()
            .map(|z| Arc::new(Zernio::new(z).unwrap())),
        waitlist: config.waitlist.as_ref().map(|w| Waitlist::new(w).unwrap()),
        fetcher: fetcher.clone(),
        routes: routes(rules()),
        fallback: rules(),
    };
    let app = App::new(config, db, services);
    Harness {
        router: server::router(app.clone()),
        app,
        messenger,
        fetcher,
        opener,
        dir,
    }
}

fn harness() -> Harness {
    harness_with(|_| {}, |e| e)
}

fn sign(body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(APP_SECRET.as_bytes()).unwrap();
    mac.update(body.as_bytes());
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

fn payload(sender: &str, message: Value) -> String {
    json!({
        "object": "instagram",
        "entry": [{ "id": ACCOUNT, "time": 1, "messaging": [{
            "sender": { "id": sender },
            "recipient": { "id": ACCOUNT },
            "timestamp": 1,
            "message": message,
        }]}],
    })
    .to_string()
}

fn reel(mid: &str, video_id: &str, caption: &str) -> Value {
    json!({ "mid": mid, "attachments": [{ "type": "ig_reel", "payload": {
        "reel_video_id": video_id,
        "title": caption,
        "url": format!("https://lookaside.fbsbx.com/ig_messaging_cdn/?asset_id={video_id}&signature=abc"),
    }}]})
}

struct Answer {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl Harness {
    async fn request(&self, request: Request<Body>) -> Answer {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        Answer {
            status,
            headers,
            body,
        }
    }

    async fn post(&self, body: String, signature: Option<String>) -> StatusCode {
        let mut request =
            Request::post("/webhook").header(header::CONTENT_TYPE, "application/json");
        if let Some(signature) = signature {
            request = request.header("x-hub-signature-256", signature);
        }
        let status = self
            .request(request.body(Body::from(body)).unwrap())
            .await
            .status;
        self.app.flush_deliveries().await;
        status
    }

    /// Delivers a signed webhook and returns what the bot said back.
    async fn deliver(&self, sender: &str, message: Value) -> Vec<String> {
        let body = payload(sender, message);
        let signature = sign(&body);
        assert_eq!(self.post(body, Some(signature)).await, StatusCode::OK);
        self.messenger.take()
    }

    async fn say(&self, mid: &str, text: &str) -> Vec<String> {
        self.deliver(OWNER, json!({ "mid": mid, "text": text }))
            .await
    }

    async fn work(&self) -> Vec<String> {
        while worker::run_one(&self.app, 0).await.unwrap() {}
        self.messenger.take()
    }

    /// Works it off, which nothing is said about, and tells where the newest reel is.
    async fn file(&self) -> &'static str {
        let said = self.work().await;
        assert!(said.is_empty(), "{said:?}");
        self.app.db.recent(1, 0).unwrap()[0].category.label()
    }

    async fn api(
        &self,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Answer {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        self.request(request.body(body).unwrap()).await
    }

    fn data(&self, rel: &str) -> PathBuf {
        self.dir.path().join("data").join(rel)
    }

    fn total(&self) -> u64 {
        self.app.db.stats().unwrap().total
    }
}

fn assert_greeted(said: &[String]) {
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("Hi, I'm gotcha."), "{said:?}");
}

#[tokio::test]
async fn share_search_send_and_unsend() {
    let h = harness();

    let said = h
        .deliver(OWNER, reel("m1", "555", "Best chowmein in Delhi 🍜"))
        .await;
    assert_greeted(&said);

    assert_eq!(h.file().await, "food");
    let stored = h.app.db.get_reel(1).unwrap().unwrap();
    assert_eq!(stored.status, ReelStatus::Ready);
    assert_eq!(stored.video_path.as_deref(), Some("media/1.mp4"));
    assert!(h.data("media/1.mp4").is_file());
    assert!(h.data("thumbs/1.jpg").is_file());

    // The same delivery again changes and says nothing.
    assert!(
        h.deliver(OWNER, reel("m1", "555", "Best chowmein in Delhi 🍜"))
            .await
            .is_empty()
    );
    assert_eq!(h.total(), 1);
    // The same reel shared in a new message is recognised.
    assert!(
        h.deliver(OWNER, reel("m2", "555", "Best chowmein in Delhi 🍜"))
            .await
            .is_empty()
    );
    assert_eq!(h.total(), 1);

    let found = h.say("m3", "find chowmein").await;
    assert_eq!(found.len(), 1, "it has no lasting link: {found:?}");
    assert!(found[0].contains("\n1. "), "{found:?}");
    assert!(!found[0].contains("fbsbx"), "temporary links are not shown");
    assert!(h.say("m4", "find zebra crossing").await[0].starts_with("Nothing saved matches"));

    assert!(h.say("m5", "send #1").await.is_empty());
    let (to, url) = h.messenger.videos.lock().unwrap().remove(0);
    assert_eq!(to, OWNER);
    let path = url.strip_prefix("https://bot.example").unwrap().to_string();
    let length = std::fs::metadata(h.data("media/1.mp4")).unwrap().len();

    let got = h.api("GET", &path, None, None).await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.headers[header::CONTENT_TYPE], "video/mp4");
    assert_eq!(
        got.headers[header::CONTENT_LENGTH],
        length.to_string().as_str()
    );
    assert_eq!(got.headers["x-content-type-options"], "nosniff");
    assert_eq!(got.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(got.body.len() as u64, length);

    let head = h.api("HEAD", &path, None, None).await;
    assert_eq!(head.status, StatusCode::OK);
    assert_eq!(
        head.headers[header::CONTENT_LENGTH],
        length.to_string().as_str()
    );
    assert!(head.body.is_empty());

    for bad in [
        path.replace("/media/1?", "/media/2?"),
        path.replace("sig=", "sig=00"),
        "/media/1?exp=1&sig=00".to_string(),
        "/media/1".to_string(),
    ] {
        assert_eq!(
            h.api("GET", &bad, None, None).await.status,
            StatusCode::FORBIDDEN,
            "{bad}"
        );
    }

    // Shared in two messages: it stays until both are unsent.
    for mid in ["m1", "m2"] {
        assert!(h.app.db.get_reel(1).unwrap().is_some());
        assert!(
            h.deliver(OWNER, json!({ "mid": mid, "is_deleted": true }))
                .await
                .is_empty()
        );
    }
    assert!(h.app.db.get_reel(1).unwrap().is_none());
    assert!(!h.data("media/1.mp4").exists());
    assert!(!h.data("thumbs/1.jpg").exists());
    assert_eq!(
        h.api("GET", &path, None, None).await.status,
        StatusCode::NOT_FOUND
    );
    // A late redelivery of the unsent message does not bring it back.
    assert!(
        h.deliver(OWNER, reel("m1", "555", "Best chowmein in Delhi 🍜"))
            .await
            .is_empty()
    );
    assert_eq!(h.total(), 0);
}

#[tokio::test]
async fn strangers_get_nothing() {
    let h = harness();
    assert!(h.deliver("222", reel("s1", "1", "spam")).await.is_empty());
    assert!(
        h.deliver("222", json!({ "mid": "s2", "text": "recent" }))
            .await
            .is_empty()
    );
    assert!(
        h.deliver(ACCOUNT, json!({ "mid": "s3", "text": "help" }))
            .await
            .is_empty()
    );
    assert_eq!(h.total(), 0);
    assert!(h.work().await.is_empty());
}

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
    let huge = "x".repeat(server::MAX_WEBHOOK_BYTES + 1);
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
    let ok = h.api("GET", &ask(VERIFY_TOKEN), None, None).await;
    assert_eq!(ok.status, StatusCode::OK);
    assert_eq!(ok.text(), "12345");
    assert!(
        ok.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
    assert_eq!(
        h.api("GET", &ask("wrong"), None, None).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        h.api("GET", "/webhook", None, None).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        h.api("GET", "/health", None, None).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn webhook_is_off_without_instagram() {
    let h = harness_with(|pairs| pairs.retain(|(k, _)| !k.starts_with("IG_")), |e| e);
    let status = h
        .api("GET", "/webhook?hub.mode=subscribe", None, None)
        .await
        .status;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        h.post("{}".into(), Some(sign("{}"))).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn api_needs_the_token_and_works_with_it() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "1", "Sunset point in Goa beach travel"))
        .await;
    h.work().await;

    for token in [None, Some("wrong"), Some("")] {
        for uri in ["/api/reels", "/api/stats", "/api/nothing"] {
            let answer = h.api("GET", uri, token, None).await;
            assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{uri}");
        }
        let delete = h.api("DELETE", "/api/reels/1", token, None).await;
        assert_eq!(delete.status, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(h.total(), 1);

    let token = Some(API_TOKEN);
    let list = h.api("GET", "/api/reels?limit=5", token, None).await;
    assert_eq!(list.status, StatusCode::OK);
    assert_eq!(list.json()["reels"][0]["id"], 1);
    assert_eq!(list.headers[header::CACHE_CONTROL], "no-store");

    let found = h.api("GET", "/api/search?q=sunset", token, None).await;
    assert_eq!(found.json()["reels"][0]["id"], 1);

    let patched = h
        .api(
            "PATCH",
            "/api/reels/1",
            token,
            Some(json!({ "category": "learning" })),
        )
        .await;
    assert_eq!(patched.status, StatusCode::OK);
    assert_eq!(patched.json()["category"], "learning");
    let by_category = h
        .api("GET", "/api/reels?category=learning", token, None)
        .await;
    assert_eq!(by_category.json()["reels"].as_array().unwrap().len(), 1);
    let skipped = h
        .api("GET", "/api/reels?category=learning&offset=1", token, None)
        .await;
    assert!(skipped.json()["reels"].as_array().unwrap().is_empty());

    for (method, uri, body) in [
        ("GET", "/api/reels/abc", None),
        ("GET", "/api/reels?limit=-1", None),
        ("GET", "/api/reels?category=nope", None),
        ("GET", "/api/search", None),
        ("PATCH", "/api/reels/1", Some(json!({ "category": "nope" }))),
        ("PATCH", "/api/reels/1", Some(json!({ "other": 1 }))),
    ] {
        let answer = h.api(method, uri, token, body).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{method} {uri}");
        assert!(answer.json()["error"].is_string());
    }
    assert_eq!(
        h.api("GET", "/api/reels/99", token, None).await.status,
        StatusCode::NOT_FOUND
    );

    assert_eq!(
        h.api("GET", "/api/stats", token, None).await.json()["total"],
        1
    );
    let geo = h.api("GET", "/api/places.geojson", token, None).await;
    assert_eq!(geo.json()["type"], "FeatureCollection");
    let kml = h.api("GET", "/api/places.kml", token, None).await;
    assert!(kml.text().contains("<kml "));

    let deleted = h.api("DELETE", "/api/reels/1", token, None).await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    assert!(!h.data("media/1.mp4").exists());
    assert_eq!(
        h.api("DELETE", "/api/reels/1", token, None).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn api_does_not_exist_without_a_token() {
    let h = harness_with(|pairs| pairs.retain(|(k, _)| *k != "API_TOKEN"), |e| e);
    for token in [None, Some(API_TOKEN)] {
        assert_eq!(
            h.api("GET", "/api/reels", token, None).await.status,
            StatusCode::NOT_FOUND
        );
    }
}

#[tokio::test]
async fn commands_are_not_repeated_by_redelivery() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    h.work().await;

    assert_eq!(
        h.say("c1", "recat 1 Shopping").await,
        ["#1 is now shopping."]
    );
    assert_eq!(
        h.app.db.get_reel(1).unwrap().unwrap().category,
        Category::Shopping
    );
    assert_eq!(h.say("c2", "delete #1").await, ["Deleted #1."]);
    assert!(h.say("c2", "delete #1").await.is_empty());
    assert_eq!(h.say("c3", "delete 1").await, ["No reel #1."]);
    assert!(h.say("c4", "help").await[0].contains("recent"));
}

#[tokio::test]
async fn pasted_links_are_saved_but_never_fetched() {
    let h = harness();
    let said = h
        .say(
            "m1",
            "paneer tikka stall https://www.instagram.com/reel/AbC123/?igsh=zzz",
        )
        .await;
    assert_greeted(&said);
    assert_eq!(h.file().await, "food");
    assert!(h.fetcher.urls.lock().unwrap().is_empty());
    let stored = h.app.db.get_reel(1).unwrap().unwrap();
    assert_eq!(
        stored.source_url.as_deref(),
        Some("https://www.instagram.com/reel/AbC123/")
    );
    assert_eq!(stored.note, "paneer tikka stall");
    assert_eq!(stored.status, ReelStatus::Ready);
    assert_eq!(
        h.say("m2", "send 1").await,
        ["https://www.instagram.com/reel/AbC123/"]
    );

    assert!(h.say("m3", "instagram.com/p/NoWords").await.is_empty());
    let said = h.work().await;
    assert!(
        said[0].starts_with("Unable to open that one, so #2 is only its link"),
        "{said:?}"
    );
    assert_eq!(
        h.app.db.get_reel(2).unwrap().unwrap().status,
        ReelStatus::Ready
    );
}

#[tokio::test]
async fn a_temporary_download_failure_is_retried_later() {
    let h = harness();
    h.fetcher
        .failures
        .lock()
        .unwrap()
        .push_back(StageError::transient(std::io::Error::other("timeout")));
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    assert!(h.work().await.is_empty(), "nothing to report yet");
    assert_eq!(
        h.app.db.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Pending
    );
    assert_eq!(
        h.fetcher.urls.lock().unwrap().len(),
        1,
        "not before its delay"
    );
}

#[tokio::test]
async fn an_unreadable_video_is_filed_from_its_caption() {
    let h = harness();
    let gone = || StageError::permanent(std::io::Error::other("403"));
    h.fetcher.failures.lock().unwrap().extend([gone(), gone()]);

    h.deliver(OWNER, reel("m1", "1", "gulab jamun recipe"))
        .await;
    assert_eq!(h.file().await, "food");
    assert_eq!(
        h.app.db.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Ready
    );
    assert!(h.say("s1", "find jamun").await[0].contains("\n1. "));

    // With no words at all there is nothing to file.
    h.deliver(OWNER, reel("m2", "2", "")).await;
    let said = h.work().await;
    assert!(
        said[0].starts_with("Unable to save the reel you sent."),
        "{said:?}"
    );
    assert_eq!(
        h.app.db.get_reel(2).unwrap().unwrap().status,
        ReelStatus::Failed
    );
}

#[tokio::test]
async fn reprocessing_without_the_media_keeps_the_old_result() {
    let h = harness_with(|pairs| pairs.push(("KEEP_VIDEOS", "false".into())), |e| e);
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    h.work().await;
    let before = h.app.db.get_reel(1).unwrap().unwrap();
    assert_eq!(before.video_path, None);
    assert!(!h.data("media/1.mp4").exists());
    assert!(before.thumbnail_path.is_some());

    h.fetcher
        .failures
        .lock()
        .unwrap()
        .push_back(StageError::permanent(std::io::Error::other("expired")));
    assert!(h.app.db.requeue(1).unwrap());
    assert!(h.work().await.is_empty());
    let after = h.app.db.get_reel(1).unwrap().unwrap();
    assert_eq!(after.status, ReelStatus::Ready);
    assert_eq!(after.summary, before.summary);
}

#[tokio::test]
async fn a_panic_or_a_failed_reply_does_not_stop_the_worker() {
    let h = harness_with(
        |_| {},
        |inner| {
            Arc::new(PanicsOnce {
                panicked: Mutex::new(false),
                inner,
            })
        },
    );
    h.deliver(OWNER, reel("m1", "1", "first")).await;
    h.deliver(OWNER, reel("m2", "2", "second")).await;
    *h.messenger.failing.lock().unwrap() = true;
    while worker::run_one(&h.app, 0).await.unwrap() {}
    let statuses: Vec<ReelStatus> = [1, 2]
        .map(|id| h.app.db.get_reel(id).unwrap().unwrap().status)
        .to_vec();
    // One job hit the panic and waits for its retry; the other is done.
    assert!(statuses.contains(&ReelStatus::Pending), "{statuses:?}");
    assert!(statuses.contains(&ReelStatus::Ready), "{statuses:?}");
}

/// An API that refuses every request, as with a bad key or no credit.
struct Refused;

#[async_trait]
impl Extractor for Refused {
    async fn extract(&self, _input: ExtractionInput<'_>) -> Result<Extraction, StageError> {
        Err(StageError::permanent(std::io::Error::other("401")))
    }
}

#[tokio::test]
async fn keyword_rules_stand_in_for_a_failing_model() {
    let h = harness_with(|_| {}, |_| Arc::new(Refused));
    h.deliver(OWNER, reel("m1", "1", "street chowmein")).await;
    assert!(h.work().await.is_empty());
    assert_eq!(
        h.app.db.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Ready
    );
}

#[tokio::test]
async fn sharing_a_failed_reel_again_retries_it() {
    let h = harness();
    h.fetcher
        .failures
        .lock()
        .unwrap()
        .push_back(StageError::permanent(std::io::Error::other("403")));
    h.deliver(OWNER, reel("m1", "7", "")).await;
    h.work().await;
    assert_eq!(
        h.app.db.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Failed
    );

    assert!(h.deliver(OWNER, reel("m2", "7", "")).await.is_empty());
    assert_eq!(h.file().await, "missed this");
    assert_eq!(
        h.app.db.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Ready
    );
    assert!(h.deliver(OWNER, reel("m3", "7", "")).await.is_empty());
    assert_eq!(h.total(), 1);
}

#[tokio::test]
async fn an_unsend_that_arrives_first_wins() {
    let h = harness();
    assert!(
        h.deliver(OWNER, json!({ "mid": "m1", "is_deleted": true }))
            .await
            .is_empty()
    );
    assert!(h.deliver(OWNER, reel("m1", "1", "momos")).await.is_empty());
    assert_eq!(h.total(), 0);
}

fn ffmpeg(args: &[&str], output: &Path) {
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y"])
        .args(args)
        .arg(output)
        .status()
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn a_video_instagram_cannot_take_is_converted_before_sending() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    h.work().await;
    // Stand in for a container Instagram does not accept.
    ffmpeg(
        &["-i", h.data("media/1.mp4").to_str().unwrap(), "-c", "copy"],
        &h.data("media/1.mkv"),
    );
    std::fs::remove_file(h.data("media/1.mp4")).unwrap();
    assert!(
        h.app
            .db
            .set_media(1, Some("media/1.mkv"), Some("thumbs/1.jpg"))
            .unwrap()
    );

    let said = h.say("m2", "send 1").await;
    assert!(
        said[0].starts_with("Shrinking the video for #1"),
        "{said:?}"
    );
    let (_, url) = h.messenger.videos.lock().unwrap().remove(0);
    let path = url.strip_prefix("https://bot.example").unwrap();
    let got = h.api("GET", path, None, None).await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.headers[header::CONTENT_TYPE], "video/mp4");
    assert_eq!(got.body, std::fs::read(h.data("send/1.mp4")).unwrap());

    assert_eq!(h.say("m3", "delete 1").await, ["Deleted #1."]);
    assert!(!h.data("send/1.mp4").exists());
    assert!(!h.data("media/1.mkv").exists());
}

/// Hears the same words in every video, or fails for good.
struct Hears(Option<&'static str>);

#[async_trait]
impl Transcriber for Hears {
    async fn transcribe(&self, speech: &[u8]) -> Result<String, StageError> {
        assert!(speech.starts_with(b"OggS"));
        match self.0 {
            Some(words) => Ok(words.into()),
            None => Err(StageError::permanent(std::io::Error::other("bad model"))),
        }
    }
}

#[tokio::test]
async fn speech_is_searchable_and_its_loss_is_not_fatal() {
    let h = build_harness(
        |_| {},
        |e| e,
        Arc::new(Hears(Some("add a pinch of saffron"))),
    );
    h.deliver(OWNER, reel("m1", "1", "dessert")).await;
    h.work().await;
    assert!(h.say("s1", "find saffron").await[0].contains("\n1. "));

    let h = build_harness(|_| {}, |e| e, Arc::new(Hears(None)));
    h.deliver(OWNER, reel("m1", "1", "dessert")).await;
    assert_eq!(h.file().await, "food");
    assert_eq!(
        h.app.db.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Ready
    );
}

/// Unreachable on the first call; rejects one name; finds everything else.
#[derive(Default)]
struct FakeGeocoder {
    queries: Mutex<Vec<String>>,
}

#[async_trait]
impl Geocoder for FakeGeocoder {
    async fn geocode(&self, query: &str) -> Result<Option<(f64, f64)>, StageError> {
        let mut queries = self.queries.lock().unwrap();
        queries.push(query.into());
        if queries.len() == 1 {
            Err(StageError::transient(std::io::Error::other("busy")))
        } else if query.starts_with("Bad") {
            Err(StageError::permanent(std::io::Error::other("400")))
        } else {
            Ok(Some((28.65, 77.23)))
        }
    }
}

#[tokio::test]
async fn places_are_located_and_mapped() {
    let h = harness();
    h.say("m1", "old delhi walk https://www.instagram.com/reel/Pl1/")
        .await;
    h.work().await;
    let place = |name: &str| ExtractedPlace {
        name: name.into(),
        city: Some("Delhi".into()),
        country: None,
    };
    let extraction = Extraction {
        category: Category::Travel,
        title: String::new(),
        summary: "A walk".into(),
        tags: vec![],
        keywords: vec![],
        places: vec![
            place("Jama <Masjid>"),
            place("Bad Place"),
            place("Jama <Masjid>"),
        ],
    };
    assert!(h.app.db.save_extraction(1, "", &extraction).unwrap());

    let geocoder = FakeGeocoder::default();
    let mut rejected = Default::default();
    let first = background::geocode_pass(&h.app, &geocoder, &mut rejected).await;
    assert!(first.is_err(), "a transient failure ends the pass");
    background::geocode_pass(&h.app, &geocoder, &mut rejected)
        .await
        .unwrap();
    let asked = geocoder.queries.lock().unwrap().len();
    background::geocode_pass(&h.app, &geocoder, &mut rejected)
        .await
        .unwrap();
    assert_eq!(
        geocoder.queries.lock().unwrap().len(),
        asked,
        "nothing asked twice"
    );

    let token = Some(API_TOKEN);
    let geo = h
        .api("GET", "/api/places.geojson", token, None)
        .await
        .json();
    assert_eq!(
        geo["features"][0]["geometry"]["coordinates"],
        json!([77.23, 28.65])
    );
    let kml = h
        .api("GET", "/api/places.kml?category=travel", token, None)
        .await
        .text();
    assert!(
        kml.contains("Jama &lt;Masjid&gt;") && !kml.contains("Bad Place"),
        "{kml}"
    );
    assert!(h.say("p1", "places").await[0].contains("Jama <Masjid>, Delhi"));
    assert!(h.say("p2", "places delhi").await[0].contains("\n1. "));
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
        background::startup_token(db, &env, start).unwrap().expose(),
        "test-access-token"
    );

    let client = FakeRefresher::default();
    background::refresh_if_due(&h.app, &client, start + 3600)
        .await
        .unwrap();
    assert!(client.adopted.lock().unwrap().is_empty(), "too young");
    background::refresh_if_due(&h.app, &client, start + 90_000)
        .await
        .unwrap();
    assert_eq!(*client.adopted.lock().unwrap(), ["refreshed-token"]);
    background::refresh_if_due(&h.app, &client, start + 90_000 + 86_400)
        .await
        .unwrap();
    assert_eq!(client.adopted.lock().unwrap().len(), 1, "weekly, not daily");

    assert_eq!(
        background::startup_token(db, &env, start).unwrap().expose(),
        "refreshed-token"
    );
    // `.env` is edited and a second process starts with the new token.
    let replaced = Secret::new("new-env-token");
    assert_eq!(
        background::startup_token(db, &replaced, start)
            .unwrap()
            .expose(),
        "new-env-token"
    );

    let broken = FakeRefresher {
        fail: true,
        ..Default::default()
    };
    background::refresh_if_due(&h.app, &broken, start + 2 * 86_400)
        .await
        .unwrap();
    // The first process still runs; its refresh must not undo the replacement.
    background::refresh_if_due(&h.app, &client, start + 30 * 86_400)
        .await
        .unwrap();
    assert_eq!(client.adopted.lock().unwrap().len(), 1);
    assert_eq!(
        background::startup_token(db, &replaced, start)
            .unwrap()
            .expose(),
        "new-env-token"
    );
}

#[test]
fn command_line_adds_and_finds_a_local_video() {
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("clip.mp4");
    make_video(&video);
    let run = |args: &[&str]| {
        // An empty environment and directory, so no real settings can leak in.
        let out = Command::new(env!("CARGO_BIN_EXE_reel-bot"))
            .args(args)
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("GEOCODER", "false")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "{args:?}: {text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        text
    };

    let added = run(&[
        "add",
        "clip.mp4",
        "--caption",
        "street chowmein",
        "--note",
        "near metro",
    ]);
    assert!(added.contains(", #1"), "{added}");
    assert!(run(&["add", "clip.mp4"]).contains("already added as #1"));
    assert!(run(&["search", "chowmein"]).contains(", #1"));
    assert!(run(&["list"]).contains(", #1"));
    assert!(run(&["show", "1"]).contains("\"status\": \"ready\""));
    assert!(run(&["delete", "1"]).contains("deleted #1"));
    assert!(!dir.path().join("data/media/1.mp4").exists());
    assert!(run(&["list"]).contains("nothing found"));
}

impl Harness {
    /// How many stored values contain `needle`, in any table.
    fn stored(&self, needle: &str) -> usize {
        let db = rusqlite::Connection::open(self.data("reel-bot.db")).unwrap();
        let mut tables = db
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap();
        let names: Vec<String> = tables
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let count = |table: &String| {
            let mut all = db.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let columns = all.column_count();
            let mut rows = all.query([]).unwrap();
            let mut found = 0;
            while let Some(row) = rows.next().unwrap() {
                let holds = |i: &usize| {
                    let value = row.get_ref_unwrap(*i);
                    value.as_str().is_ok_and(|text| text.contains(needle))
                };
                found += (0..columns).filter(holds).count();
            }
            found
        };
        names.iter().map(count).sum()
    }

    async fn unsend(&self, mid: &str) {
        let said = self
            .deliver(OWNER, json!({ "mid": mid, "is_deleted": true }))
            .await;
        assert!(said.is_empty(), "{said:?}");
    }

    fn get(&self, id: i64) -> reel_bot::types::Reel {
        self.app.db.get_reel(id).unwrap().unwrap()
    }

    fn fail_next_download(&self) {
        self.fetcher
            .failures
            .lock()
            .unwrap()
            .push_back(StageError::permanent(std::io::Error::other("403")));
    }
}

#[tokio::test]
async fn s1_only_reels_are_stored_not_what_people_type() {
    let h = harness();
    h.say("t1", "find MYPRIVATETEXT").await;
    h.deliver("666", reel("s1", "1", "STRANGERSECRET")).await;
    let body = "UNREADABLE {".to_string();
    let signature = sign(&body);
    assert_eq!(h.post(body, Some(signature)).await, StatusCode::OK);
    for text in ["MYPRIVATETEXT", "STRANGERSECRET", "UNREADABLE"] {
        assert_eq!(h.stored(text), 0, "{text}");
    }
}

#[tokio::test]
async fn s1_delete_purges_every_message_that_referred_to_the_reel() {
    let h = harness();
    h.fail_next_download();
    h.deliver(OWNER, reel("m1", "v1", "")).await;
    h.work().await;
    // A revival, then a plain duplicate.
    h.deliver(OWNER, reel("m2", "v1", "SECONDCAPTION")).await;
    h.work().await;
    h.deliver(OWNER, reel("m3", "v1", "THIRDCAPTION")).await;
    assert!(h.stored("SECONDCAPTION") > 0);

    h.say("c1", "delete 1").await;
    assert_eq!(h.stored("SECONDCAPTION") + h.stored("THIRDCAPTION"), 0);
    // Meta delivering one of them again must not put the content back.
    h.deliver(OWNER, reel("m2", "v1", "SECONDCAPTION")).await;
    assert_eq!(h.stored("SECONDCAPTION"), 0);
}

#[tokio::test]
async fn s1_a_redelivery_of_an_unsent_message_is_not_stored() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "v1", "REDELIVERED")).await;
    h.unsend("m1").await;
    assert_eq!(h.stored("REDELIVERED"), 0);
    assert!(
        h.deliver(OWNER, reel("m1", "v1", "REDELIVERED"))
            .await
            .is_empty()
    );
    assert_eq!(h.stored("REDELIVERED"), 0);
    // Nor when the unsend arrived first.
    h.unsend("m9").await;
    h.deliver(OWNER, reel("m9", "v9", "NEVERSEEN")).await;
    assert_eq!(h.stored("NEVERSEEN"), 0);
}

#[tokio::test]
async fn s1_deleting_forgets_the_cached_places() {
    let h = harness();
    for (mid, vid) in [("m1", "1"), ("m2", "2")] {
        h.deliver(OWNER, reel(mid, vid, "cafe")).await;
    }
    let place = |name: &str| ExtractedPlace {
        name: name.into(),
        city: Some("Delhi".into()),
        country: None,
    };
    let save = |id: i64, places: Vec<ExtractedPlace>| {
        let extraction = Extraction {
            category: Category::Food,
            title: String::new(),
            summary: "x".into(),
            tags: vec![],
            keywords: vec![],
            places,
        };
        h.app.db.save_extraction(id, "", &extraction).unwrap();
    };
    save(1, vec![place("Secretcafe"), place("Shared Stall")]);
    save(2, vec![place("Shared Stall")]);
    let geocoder = FakeGeocoder::default();
    geocoder
        .queries
        .lock()
        .unwrap()
        .push("skip the failure".into());
    background::geocode_pass(&h.app, &geocoder, &mut Default::default())
        .await
        .unwrap();
    let cached = |q: &str| h.app.db.geocode_cache_get(q).unwrap().is_some();
    assert!(cached("secretcafe, delhi") && cached("shared stall, delhi"));

    h.say("c1", "delete 1").await;
    assert!(!cached("secretcafe, delhi"));
    assert!(cached("shared stall, delhi"), "another reel still uses it");
}

#[tokio::test(flavor = "multi_thread")]
async fn s3_slow_unsigned_requests_do_not_block_webhooks() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let h = harness();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(server::serve(
        h.app.clone(),
        listener,
        std::future::pending(),
    ));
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

#[tokio::test]
async fn s7_replies_carry_no_links_of_a_strangers_choosing() {
    let h = harness();
    let caption = "momos at EVIL.example, www.evil.example/a \u{1F4CD} Evil.Example Cafe, Delhi \
                   https://evil.example/login #evil";
    let mut said = h.deliver(OWNER, reel("m1", "1", caption)).await;
    said.extend(h.say("m2", "find momos").await); // still pending: shows the caption
    said.extend(h.work().await);
    for (mid, text) in [
        ("s1", "momos"),
        ("s2", "info 1"),
        ("s3", "places"),
        ("s4", "places delhi"),
        ("s5", "recent"),
        ("s6", "zzz evil.example"),
        ("s7", "recat 1 evil.example"),
    ] {
        said.extend(h.say(mid, text).await);
    }
    for reply in &said {
        let lower = reply.to_lowercase();
        assert!(
            !lower.contains("evil.example") && !lower.contains("://"),
            "{reply}"
        );
    }
    let stored = h.get(1);
    let kept = format!("{} {:?} {:?}", stored.summary, stored.places, stored.tags);
    assert!(!kept.to_lowercase().contains("evil.example"), "{kept}");
}

#[tokio::test]
async fn s8_files_written_just_before_a_crash_go_with_the_reel() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    // Written, but the process died before recording them.
    std::fs::write(h.data("media/1.mp4"), "video").unwrap();
    std::fs::write(h.data("thumbs/1.jpg"), "frame").unwrap();
    h.unsend("m1").await;
    assert!(!h.data("media/1.mp4").exists());
    assert!(!h.data("thumbs/1.jpg").exists());
}

#[tokio::test]
async fn b1_words_sent_with_a_saved_link_are_added() {
    let h = harness();
    let link = "https://www.instagram.com/reel/abc/";
    h.say("m1", link).await;
    h.work().await;
    let said = h
        .say("m2", &format!("best momos majnu ka tila {link}"))
        .await;
    assert!(said.is_empty(), "{said:?}");
    assert!(h.work().await.is_empty());
    assert_eq!(h.get(1).note, "best momos majnu ka tila");
    assert_eq!(h.get(1).status, ReelStatus::Ready);
    assert_eq!(h.get(1).category, Category::Food, "processed again");
    assert!(h.say("s1", "find momos").await[0].contains("\n1. "));

    let said = h
        .say("m3", &format!("Best  MOMOS majnu ka tila {link}"))
        .await;
    assert!(said.is_empty(), "{said:?}");
    assert_eq!(h.get(1).note, "best momos majnu ka tila");

    h.say("m4", &format!("go on a sunday {link}")).await;
    assert_eq!(h.get(1).note, "best momos majnu ka tila\ngo on a sunday");

    for i in 0..10 {
        h.say(
            &format!("n{i}"),
            &format!("{} {i} {link}", "long ".repeat(200)),
        )
        .await;
    }
    assert!(h.get(1).note.len() <= 4000);
    let long = format!("{} {link}", "more ".repeat(300));
    let said = h.say("m5", &long).await;
    assert_eq!(said, ["Unable to add that to #1: its note is full."]);
}

#[tokio::test]
async fn b1_words_sent_with_a_reshared_reel_are_added() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "5", "")).await;
    h.work().await;
    let mut again = reel("m2", "5", "weekend thali");
    again["text"] = json!("sharma ji ka dhaba jaipur");
    assert!(h.deliver(OWNER, again).await.is_empty());
    h.work().await;
    let stored = h.get(1);
    assert_eq!(stored.note, "sharma ji ka dhaba jaipur");
    assert_eq!(stored.caption, "weekend thali");
    assert!(h.say("s1", "find dhaba").await[0].contains("\n1. "));
}

#[tokio::test]
async fn b1_a_pasted_link_revives_a_failed_reel() {
    let h = harness();
    let link = "https://www.instagram.com/reel/Zz9/";
    h.say("m1", link).await;
    let job = h
        .app
        .db
        .claim_job(now(), 60, &HashSet::new())
        .unwrap()
        .unwrap();
    h.app.db.fail_job(job.id, "boom", None).unwrap();
    assert_eq!(h.get(1).status, ReelStatus::Failed);

    assert!(h.say("m2", link).await.is_empty());
    h.work().await;
    assert_eq!(h.get(1).status, ReelStatus::Ready);
}

#[tokio::test]
async fn b2_a_crash_after_saving_leaves_the_reel_filed() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "555", "Best chowmein in Delhi"))
        .await;
    // The process dies between saving the result and completing the job.
    h.app
        .db
        .claim_job(now(), 4200, &HashSet::new())
        .unwrap()
        .unwrap();
    let extraction = Extraction {
        category: Category::Food,
        title: String::new(),
        summary: "Best chowmein".into(),
        tags: vec![],
        keywords: vec![],
        places: vec![],
    };
    h.app.db.save_extraction(1, "", &extraction).unwrap();
    h.app.db.release_jobs().unwrap();
    assert!(h.work().await.is_empty());
    assert_eq!(h.get(1).status, ReelStatus::Ready);
}

#[tokio::test]
async fn b3_a_revived_reel_downloads_its_media_again() {
    let h = harness();
    let bad = h.dir.path().join("bad.bin");
    std::fs::write(&bad, b"\0\0\0\x18ftypisomgarbagegarbage").unwrap();
    *h.fetcher.picture.lock().unwrap() = Some(bad);
    h.deliver(OWNER, reel("m1", "77", "")).await;
    h.work().await;
    assert_eq!(h.get(1).status, ReelStatus::Failed);

    *h.fetcher.picture.lock().unwrap() = None;
    assert!(h.deliver(OWNER, reel("m2", "77", "")).await.is_empty());
    assert_eq!(h.file().await, "missed this");
    assert_eq!(h.fetcher.urls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn b4_lines_in_a_note_are_kept() {
    let h = harness();
    h.say(
        "m1",
        "https://www.instagram.com/reel/q/\n\u{1F4CD} Cafe Blue, Delhi\ngreat coffee, loved it",
    )
    .await;
    h.work().await;
    let stored = h.get(1);
    assert_eq!(
        stored.note,
        "\u{1F4CD} Cafe Blue, Delhi\ngreat coffee, loved it"
    );
    assert_eq!(stored.places.len(), 1, "{:?}", stored.places);
    assert_eq!(stored.places[0].name, "Cafe Blue");
    assert_eq!(stored.places[0].city.as_deref(), Some("Delhi"));
}

#[tokio::test]
async fn b5_media_on_an_unlisted_host_is_reported() {
    let h = harness();
    let message = |mid: &str, id: &str, title: &str| {
        json!({ "mid": mid, "attachments": [{ "type": "ig_reel", "payload": {
            "reel_video_id": id, "title": title,
            "url": "https://video.newcdn.example/x.mp4?id=".to_string() + id,
        }}]})
    };
    h.deliver(OWNER, message("m1", "9", "nice momos")).await;
    assert_eq!(h.file().await, "food");
    assert!(h.fetcher.urls.lock().unwrap().is_empty());

    h.deliver(OWNER, message("m2", "10", "")).await;
    let said = h.work().await;
    assert!(
        said[0].starts_with("Unable to save the reel you sent."),
        "{said:?}"
    );
}

#[tokio::test]
async fn b9_a_latin_dish_name_finds_a_devanagari_caption() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "1", "दिल्ली के मशहूर मोमो")).await;
    h.work().await;
    assert!(h.say("s1", "find momos").await[0].contains("\n1. "));
    assert!(h.say("s2", "find delhi ke momos").await[0].contains("\n1. "));
}

#[tokio::test]
async fn b10_unsending_one_of_two_shares_keeps_the_reel() {
    let h = harness();
    let mut first = reel("m1", "5", "momos");
    first["text"] = json!("zebraword from the first");
    h.deliver(OWNER, first).await;
    h.work().await;
    let mut second = reel("m2", "5", "momos");
    second["text"] = json!("giraffeword from the second");
    h.deliver(OWNER, second).await;
    h.work().await;

    h.unsend("m1").await;
    assert_eq!(h.total(), 1);
    // The unsent words go, the reel is processed again and stays quiet.
    assert!(h.work().await.is_empty());
    let stored = h.get(1);
    assert_eq!(stored.note, "giraffeword from the second");
    assert_eq!(stored.status, ReelStatus::Ready);
    assert!(!format!("{stored:?}").contains("zebraword"));
    assert_eq!(h.stored("zebraword"), 0);
    assert!(h.say("s1", "find zebraword").await[0].starts_with("Nothing saved matches"));

    h.unsend("m2").await;
    assert_eq!(h.total(), 0);
    assert!(!h.data("media/1.mp4").exists());
}

#[tokio::test]
async fn b16_a_requeued_reel_is_not_reported_as_failed() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "1", "")).await;
    h.fail_next_download();
    let db = h.app.db.clone();
    *h.fetcher.during.lock().unwrap() = Some(Box::new(move || {
        db.requeue(1).unwrap();
    }));
    assert!(worker::run_one(&h.app, 0).await.unwrap());
    let said = h.messenger.take();
    assert!(said.is_empty(), "{said:?}");
    // The new job still runs.
    assert_eq!(h.file().await, "missed this");
}

/// Runs the binary with nothing from the caller's environment.
fn cli(dir: &Path, envs: &[(&str, &str)], args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_reel-bot"))
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("GEOCODER", "false")
        .envs(envs.iter().copied())
        .output()
        .unwrap()
}

fn said(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn cli_store(dir: &Path) -> Db {
    files::prepare_data_dir(&dir.join("data")).unwrap();
    Db::open(&dir.join("data/reel-bot.db")).unwrap()
}

fn file_key(path: &Path) -> String {
    use sha2::Digest;
    let digest = hex::encode(Sha256::digest(std::fs::read(path).unwrap()));
    format!("cli-{}", &digest[..32])
}

fn waiting_reel(message_id: &str, caption: &str) -> reel_bot::types::NewReel {
    reel_bot::types::NewReel {
        sender_id: "cli".into(),
        message_id: message_id.into(),
        caption: caption.into(),
        ..Default::default()
    }
}

#[test]
fn b7_adding_again_repairs_a_reel_left_without_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("clip.mp4");
    make_video(&video);
    // What an `add` that stopped after inserting leaves behind.
    cli_store(dir.path())
        .insert_reel(&waiting_reel(&file_key(&video), "street chowmein"))
        .unwrap();
    let out = cli(dir.path(), &[], &["add", "clip.mp4"]);
    assert!(out.status.success(), "{}", said(&out));
    assert!(
        dir.path().join("data/media/1.mp4").is_file(),
        "{}",
        said(&out)
    );
    assert!(said(&cli(dir.path(), &[], &["add", "clip.mp4"])).contains("already added as #1"));
}

#[test]
fn b11_doctor_refuses_what_serve_would() {
    let dir = tempfile::tempdir().unwrap();
    let instagram = [
        ("IG_APP_SECRET", "test-secret"),
        ("IG_VERIFY_TOKEN", "test-verify"),
        ("IG_ACCESS_TOKEN", "test-token"),
    ];
    let good = cli(dir.path(), &instagram, &["doctor"]);
    assert!(good.status.success(), "{}", said(&good));

    for bad in [
        [
            instagram.as_slice(),
            &[("IG_API_BASE", "http://graph.example")],
        ]
        .concat(),
        vec![("ANTHROPIC_API_KEY", "test-key"), ("LLM_EFFORT", "turbo")],
        vec![
            ("GEOCODER", "true"),
            ("GEOCODER_BASE_URL", "ftp://x.example"),
        ],
    ] {
        let out = cli(dir.path(), &bad, &["doctor"]);
        assert!(!out.status.success(), "{bad:?}: {}", said(&out));
    }
}

#[test]
fn b12_commands_process_only_their_own_reel() {
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("clip.mp4");
    make_video(&video);
    let server = cli_store(dir.path());
    server.insert_reel(&waiting_reel("other", "momos")).unwrap();

    let out = cli(
        dir.path(),
        &[],
        &["add", "clip.mp4", "--caption", "chowmein"],
    );
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(
        server.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Pending,
        "somebody else's job was run"
    );
    let out = cli(dir.path(), &[], &["reprocess", "2"]);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(
        server.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Pending
    );

    // While another live process holds the job, it is left to that one.
    let held = server
        .claim_job(now(), 4200, &HashSet::new())
        .unwrap()
        .unwrap();
    assert_eq!(held.reel_id, 1);
    let out = cli(dir.path(), &[], &["reprocess", "1"]);
    assert!(!out.status.success());
    assert!(said(&out).contains("another process"), "{}", said(&out));
}

#[test]
fn b13_a_second_interrupt_stops_at_once() {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir().unwrap();
    let address = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let mut child = Command::new(env!("CARGO_BIN_EXE_reel-bot"))
        .arg("serve")
        .current_dir(dir.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("GEOCODER", "false")
        .env("BIND_ADDR", address.to_string())
        .env("IG_APP_SECRET", "test-secret")
        .env("IG_VERIFY_TOKEN", "test-verify")
        .env("IG_ACCESS_TOKEN", "test-token")
        .env("IG_API_BASE", "http://127.0.0.1:9/v1")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut log = BufReader::new(child.stderr.take().unwrap()).lines();
    assert!(log.any(|l| l.unwrap().contains("listening")));
    let drain = std::thread::spawn(move || log.for_each(drop));

    // A request still in flight makes the orderly stop wait.
    let mut held = std::net::TcpStream::connect(address).unwrap();
    let forged = "0".repeat(64);
    write!(
        held,
        "POST /webhook HTTP/1.1\r\nhost: x\r\nx-hub-signature-256: sha256={forged}\r\ncontent-length: 100\r\n\r\nx"
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));

    let interrupt = || {
        let status = Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
    };
    let start = std::time::Instant::now();
    interrupt();
    std::thread::sleep(std::time::Duration::from_millis(500));
    interrupt();
    let status = child.wait().unwrap();
    assert!(
        start.elapsed() < std::time::Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(status.code(), Some(130));
    drain.join().unwrap();
}

/// Unsent words must not come back through a job that was already running.
#[tokio::test]
async fn b10_a_running_job_does_not_write_back_unsent_words() {
    let h = harness();
    let mut first = reel("m1", "5", "");
    first["text"] = json!("zebraword");
    h.deliver(OWNER, first).await;
    h.deliver(OWNER, reel("m2", "5", "")).await;
    let app = h.app.clone();
    *h.fetcher.during.lock().unwrap() = Some(Box::new(move || {
        app.db.delete_by_message(OWNER, "m1").unwrap();
    }));
    assert!(worker::run_one(&h.app, 0).await.unwrap());
    assert!(!format!("{:?}", h.get(1)).contains("zebraword"));
    assert_eq!(h.file().await, "missed this");
    assert!(!format!("{:?}", h.get(1)).contains("zebraword"));
}

#[tokio::test]
async fn s1_nothing_of_a_deleted_reel_is_left_in_the_database_files() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "1", "ZZCAPTIONWORD")).await;
    let extraction = Extraction {
        category: Category::Food,
        title: String::new(),
        summary: "ZZSUMMARYWORD".into(),
        tags: vec!["zztagword".into()],
        keywords: vec![],
        places: vec![ExtractedPlace {
            name: "Zzsecretcafe".into(),
            city: None,
            country: None,
        }],
    };
    h.app
        .db
        .save_extraction(1, "ZZSPOKENWORD", &extraction)
        .unwrap();
    // Past the fake's first answer, which is a failure.
    let geocoder = FakeGeocoder::default();
    geocoder.queries.lock().unwrap().push("earlier".into());
    background::geocode_pass(&h.app, &geocoder, &mut Default::default())
        .await
        .unwrap();
    assert!(
        h.app
            .db
            .geocode_cache_get("zzsecretcafe")
            .unwrap()
            .is_some()
    );
    h.unsend("m1").await;
    for file in ["reel-bot.db", "reel-bot.db-wal"] {
        let bytes = std::fs::read(h.data(file)).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes).to_lowercase();
        for word in ["zzcaption", "zzsummary", "zztag", "zzspoken", "zzsecret"] {
            assert!(!text.contains(word), "{word} left in {file}");
        }
    }
}

/// The token in the link the bot sends for `web`.
async fn web_token(h: &Harness) -> String {
    let replies = h.say("web-1", "web").await;
    let (_, token) = replies[0]
        .split_once("https://bot.example/app#k=")
        .unwrap_or_else(|| panic!("no link in {replies:?}"));
    token.trim().to_string()
}

#[tokio::test]
async fn the_web_library_opens_only_with_a_link_from_the_chat() {
    let h = harness();
    h.deliver(
        OWNER,
        reel("m1", "1", "Chowmein food 📍 Indiranagar, Bengaluru"),
    )
    .await;
    h.work().await;
    let token = web_token(&h).await;
    let token = Some(token.as_str());

    let forged = h
        .app
        .sessions
        .as_ref()
        .unwrap()
        .issue("222", now())
        .unwrap();
    let old = h.app.sessions.as_ref().unwrap().issue(OWNER, 0).unwrap();
    for bad in [
        None,
        Some(""),
        Some(API_TOKEN),
        // Genuine, but its owner is not on the allowlist, or it is too old.
        Some(forged.as_str()),
        Some(old.as_str()),
    ] {
        for (method, uri) in [
            ("GET", "/app/api/me"),
            ("GET", "/app/api/reels"),
            ("GET", "/app/api/places"),
            ("GET", "/app/api/reels/1/thumb"),
            ("DELETE", "/app/api/reels/1"),
        ] {
            let answer = h.api(method, uri, bad, None).await;
            assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{method} {uri}");
        }
    }
    assert_eq!(h.total(), 1);
    // The two APIs do not accept each other's tokens.
    assert_eq!(
        h.api("GET", "/api/reels", token, None).await.status,
        StatusCode::UNAUTHORIZED
    );

    let me = h.api("GET", "/app/api/me", token, None).await;
    assert_eq!(me.json()["total"], 1);
    assert_eq!(me.headers[header::CACHE_CONTROL], "no-store");

    let list = h.api("GET", "/app/api/reels", token, None).await;
    let card = &list.json()["reels"][0];
    assert_eq!(card["id"], 1);
    assert_eq!(card["thumb"], true);
    for private in [
        "sender_id",
        "message_id",
        "video_path",
        "source_url",
        "note",
    ] {
        assert!(card.get(private).is_none(), "{private} is exposed");
    }
    // A media link would expire, so it is not offered as the reel's page.
    assert!(card["link"].is_null());

    let thumb = h.api("GET", "/app/api/reels/1/thumb", token, None).await;
    assert_eq!(thumb.status, StatusCode::OK);
    assert_eq!(thumb.headers[header::CONTENT_TYPE], "image/jpeg");

    let asked = h
        .api(
            "GET",
            "/app/api/reels?q=5%20best%20food%20spots%20in%20bangalore",
            token,
            None,
        )
        .await;
    assert_eq!(asked.json()["reels"][0]["id"], 1);
    assert_eq!(asked.json()["more"], false);

    let moved = h
        .api(
            "PATCH",
            "/app/api/reels/1",
            token,
            Some(json!({ "category": "travel" })),
        )
        .await;
    assert_eq!(moved.status, StatusCode::NO_CONTENT);
    let travel = h
        .api("GET", "/app/api/reels?category=travel", token, None)
        .await;
    assert_eq!(travel.json()["reels"][0]["category"], "travel");

    for (method, uri, body, status) in [
        ("GET", "/app/api/reels?category=nope", None, 400),
        ("GET", "/app/api/reels?offset=-1", None, 400),
        ("GET", "/app/api/reels/abc/thumb", None, 400),
        ("GET", "/app/api/reels/9/thumb", None, 404),
        ("GET", "/app/api/nothing", None, 404),
        (
            "PATCH",
            "/app/api/reels/9",
            Some(json!({ "category": "food" })),
            404,
        ),
        (
            "PATCH",
            "/app/api/reels/1",
            Some(json!({ "category": "x" })),
            400,
        ),
    ] {
        let answer = h.api(method, uri, token, body).await;
        assert_eq!(answer.status.as_u16(), status, "{method} {uri}");
    }

    let deleted = h.api("DELETE", "/app/api/reels/1", token, None).await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    assert_eq!(h.total(), 0);
}

#[tokio::test]
async fn each_sender_has_a_library_of_their_own() {
    const OTHER: &str = "222";
    let h = harness_with(
        |pairs| {
            pairs.retain(|(name, _)| *name != "ALLOWED_SENDER_IDS");
            pairs.push(("ALLOWED_SENDER_IDS", format!("{OWNER},{OTHER}")));
        },
        |e| e,
    );
    let caption = "momos 📍 Indiranagar, Bengaluru";
    h.deliver(OWNER, reel("m1", "1", caption)).await;
    // The very same reel: it is new to this person, not a duplicate.
    assert_greeted(&h.deliver(OTHER, reel("o1", "1", caption)).await);
    h.deliver(OWNER, reel("m2", "2", "secret garden")).await;
    h.work().await;

    let ask = async |mid: &str, text: &str| {
        h.deliver(OTHER, json!({ "mid": mid, "text": text }))
            .await
            .join("\n")
    };
    for (mid, text) in [
        ("a1", "recent"),
        ("a2", "momos"),
        ("a3", "food"),
        ("a4", "places"),
        ("a5", "places bengaluru"),
        // Misspelt, so the second, corrected search runs too.
        ("a6", "momso"),
    ] {
        let said = ask(mid, text).await;
        assert!(
            !said.contains("#2") && !said.contains("\n2. "),
            "{text}: {said}"
        );
        let listed = h.app.db.kv_get(&format!("list:{OTHER}")).unwrap();
        assert!(listed.unwrap().ends_with("\"ids\":[2]}"), "{text}: {said}");
    }
    assert!(ask("b1", "stats").await.starts_with("1 "));
    // Neither the number that the other person has nor the id of their reel opens it.
    for number in [2, 3] {
        for command in ["info", "send", "delete"] {
            let said = ask(
                &format!("{command}{number}"),
                &format!("{command} {number}"),
            )
            .await;
            assert_eq!(said, format!("No reel #{number}."), "{command}");
        }
        let said = ask(&format!("r{number}"), &format!("recat {number} travel")).await;
        assert_eq!(said, format!("No reel #{number}."));
    }
    assert_eq!(h.get(3).number, 2);
    assert!(
        !ask("d1", "find secret garden")
            .await
            .contains("ecret garden\n")
    );

    let token = h
        .app
        .sessions
        .as_ref()
        .unwrap()
        .issue(OTHER, now())
        .unwrap();
    let token = Some(token.as_str());
    let list = h.api("GET", "/app/api/reels", token, None).await;
    assert_eq!(list.json()["reels"].as_array().unwrap().len(), 1);
    assert_eq!(list.json()["reels"][0]["id"], 2);
    let me = h.api("GET", "/app/api/me", token, None).await;
    assert_eq!(me.json()["total"], 1);
    let travel = Some(json!({ "category": "travel" }));
    for (method, uri, body) in [
        ("GET", "/app/api/reels/1/thumb", None),
        ("PATCH", "/app/api/reels/1", travel),
        ("DELETE", "/app/api/reels/1", None),
    ] {
        let answer = h.api(method, uri, token, body).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{method} {uri}");
    }

    // Taking back one's own message leaves the other library alone.
    h.deliver(OTHER, json!({ "mid": "o1", "is_deleted": true }))
        .await;
    assert_eq!(h.total(), 2);
    assert_eq!(h.get(1).category.as_str(), "food");
}

#[tokio::test]
async fn the_library_page_runs_only_its_own_scripts() {
    let h = harness();
    for (uri, kind) in [
        ("/app", "text/html"),
        ("/assets/base.css", "text/css"),
        ("/assets/app.css", "text/css"),
        ("/assets/map.js", "text/javascript"),
        ("/assets/app.js", "text/javascript"),
        ("/assets/mark.svg", "image/svg+xml"),
        ("/assets/icon.svg", "image/svg+xml"),
        ("/assets/icon-32.png", "image/png"),
        ("/assets/apple-touch-icon.png", "image/png"),
    ] {
        let page = h.api("GET", uri, None, None).await;
        assert_eq!(page.status, StatusCode::OK, "{uri}");
        let content_type = page.headers[header::CONTENT_TYPE].to_str().unwrap();
        assert!(content_type.starts_with(kind), "{uri}: {content_type}");
        let policy = page.headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(policy.contains("script-src 'self';"), "{policy}");
        assert!(!policy.contains("unsafe"), "{policy}");
        assert_eq!(page.headers[header::REFERRER_POLICY], "no-referrer");
    }
    // Inline scripts and styles would be refused by that policy.
    let html = h.api("GET", "/app", None, None).await.text();
    assert!(!html.contains("<style") && !html.contains("style=\""));
    assert_eq!(
        html.matches("<script").count(),
        html.matches("<script defer src=").count()
    );
    let health = h.api("GET", "/health", None, None).await;
    assert_eq!(health.text(), "ok");
    assert_eq!(
        health.headers[header::CONTENT_SECURITY_POLICY],
        "default-src 'none'; frame-ancestors 'none'"
    );
    assert_eq!(
        h.api("GET", "/assets/../.env", None, None).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn without_a_public_address_there_is_no_web_link() {
    let h = harness_with(
        |pairs| pairs.retain(|(k, _)| *k != "PUBLIC_BASE_URL"),
        |e| e,
    );
    let replies = h.say("w1", "web").await;
    assert!(replies[0].contains("PUBLIC_BASE_URL"), "{replies:?}");
}

fn set(pairs: &mut Vec<(&'static str, String)>, name: &'static str, value: &str) {
    pairs.retain(|(n, _)| *n != name);
    pairs.push((name, value.into()));
}

/// Notes how many pictures it was shown.
struct Looks {
    seen: Mutex<Vec<(usize, String)>>,
    answer: Category,
}

#[async_trait]
impl Extractor for Looks {
    async fn extract(&self, input: ExtractionInput<'_>) -> Result<Extraction, StageError> {
        self.seen
            .lock()
            .unwrap()
            .push((input.frames.len(), input.caption.into()));
        Ok(Extraction {
            category: self.answer,
            title: String::new(),
            summary: format!("seen in {} frames", input.frames.len()),
            tags: vec!["waterfall".into()],
            keywords: vec![],
            places: vec![],
        })
    }
}

fn looking(answer: Category) -> (Harness, Arc<Looks>) {
    let eyes = Arc::new(Looks {
        seen: Mutex::default(),
        answer,
    });
    let h = harness_with(|p| set(p, "OPEN_LINKS", "true"), |_| eyes.clone());
    (h, eyes)
}

#[tokio::test]
async fn a_pasted_link_is_opened_and_its_video_watched() {
    let (h, eyes) = looking(Category::Travel);
    h.opener.answers.lock().unwrap().push_back(Ok(Opened {
        media_url: Some("https://x.fbcdn.net/v.mp4?sig=1".into()),
        caption: "Unique places around Gokarna".into(),
        ..Opened::default()
    }));
    let link = "https://www.instagram.com/reel/AbC123/";
    assert_greeted(&h.say("m1", link).await);
    assert_eq!(h.file().await, "travel");
    assert_eq!(*h.opener.links.lock().unwrap(), [link]);
    let seen = eyes.seen.lock().unwrap().clone();
    assert!(seen[0].0 > 1, "several frames were looked at: {seen:?}");
    assert_eq!(seen[0].1, "Unique places around Gokarna");

    let stored = h.get(1);
    assert_eq!(stored.caption, "Unique places around Gokarna");
    assert!(stored.thumbnail_path.is_some());
    // The link gives the reel back, so the video need not stay.
    assert_eq!(stored.video_path, None);
    assert!(!h.data("media/1.mp4").exists());
    assert_eq!(h.say("m2", "send 1").await, [link]);
    assert!(h.say("m3", "find gokarna").await[0].contains("\n1. "));

    // Deleted since: what was seen in the video is not forgotten.
    h.say("m4", &format!("go in october {link}")).await;
    h.work().await;
    let after = h.get(1);
    assert_eq!(after.status, ReelStatus::Ready);
    assert_eq!(after.tags, ["waterfall"]);
    assert_eq!(after.note, "go in october");
}

#[tokio::test]
async fn a_link_that_leads_off_the_media_hosts_is_not_followed() {
    let (h, _) = looking(Category::Travel);
    h.opener.answers.lock().unwrap().push_back(Ok(Opened {
        media_url: Some("https://192.168.0.1/admin".into()),
        ..Opened::default()
    }));
    h.say("m1", "https://www.instagram.com/reel/AbC123/").await;
    h.work().await;
    assert!(h.fetcher.urls.lock().unwrap().is_empty());
    assert_eq!(h.get(1).status, ReelStatus::Failed);
}

#[tokio::test]
async fn what_cannot_be_placed_is_missed_until_it_is_moved() {
    // The post is gone and came without words.
    let (h, _) = looking(Category::Missed);
    h.say("m1", "https://www.instagram.com/reel/Gone1/").await;
    let said = h.work().await;
    assert!(
        said[0].starts_with("Unable to save this reel:\nhttps://www.instagram.com/reel/Gone1/\n"),
        "{said:?}"
    );
    assert_eq!(h.get(1).category, Category::Missed);
    // Watched, but it says nothing.
    h.deliver(OWNER, reel("m2", "2", "")).await;
    assert_eq!(h.file().await, "missed this");
    assert_eq!(h.get(2).status, ReelStatus::Ready);

    let list = h.say("a1", "missed this").await;
    assert!(
        list[0].starts_with("2 saved that I couldn't place") && list[0].contains("\n2. "),
        "{list:?}"
    );
    assert_eq!(h.say("a2", "recat 2 food").await, ["#2 is now food."]);
    assert!(!h.say("a3", "missed").await[0].contains("\n2. "));
}

#[tokio::test]
async fn a_folder_of_two_words_is_filed_listed_and_chosen() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "1", "BMW K1300R motorcycle review"))
        .await;
    assert_eq!(h.file().await, "bikes & cars");
    for (id, text) in [("a1", "bikes"), ("a2", "find bike"), ("a3", "bikes & cars")] {
        let said = h.say(id, text).await;
        assert!(said[0].contains("\n1. BMW K1300R"), "{text}: {said:?}");
    }
    assert_eq!(
        h.say("a4", "recat 1 bucket list").await,
        ["#1 is now bucket list."]
    );
    let said = h.say("a5", "bucket list").await;
    assert!(said[0].starts_with("1 saved in bucket list"), "{said:?}");
    assert_eq!(h.say("a6", "cars").await, ["Nothing in bikes & cars yet."]);
    let said = h.say("a7", "recat 1 eats").await;
    assert!(said[0].contains("bucket list, bikes & cars, "), "{said:?}");
}

#[tokio::test]
async fn open_signup_gives_everyone_a_library_and_a_limit() {
    let h = harness_with(
        |p| {
            set(p, "OPEN_SIGNUP", "true");
            set(p, "DAILY_LIMIT", "2");
        },
        |e| e,
    );
    let new = "777";
    let text = |mid: &str, t: &str| json!({ "mid": mid, "text": t });
    let hello = h.deliver(new, text("h1", "hello")).await;
    assert!(hello[0].starts_with("Hi, I'm gotcha."), "{hello:?}");
    for i in 1..=2 {
        let said = h
            .deliver(new, reel(&format!("m{i}"), &format!("{i}"), "momos"))
            .await;
        assert!(said.is_empty(), "{said:?}");
    }
    // Deleting makes no room, and the listed owner has no limit.
    h.deliver(new, text("d1", "delete 1")).await;
    let said = h.deliver(new, reel("m3", "3", "momos")).await;
    assert!(said[0].contains("2 reels a day is the most"), "{said:?}");
    for i in 4..=7 {
        let said = h
            .deliver(OWNER, reel(&format!("m{i}"), &format!("{i}"), "dosa"))
            .await;
        assert_eq!(said.len(), usize::from(i == 4), "a greeting: {said:?}");
    }
    h.work().await;

    let asked = h.deliver(new, text("f1", "forget me")).await;
    assert!(asked[0].contains("all 1 reels"), "{asked:?}");
    assert_eq!(h.total(), 5);
    h.deliver(new, text("f2", "forget me yes")).await;
    assert_eq!(h.total(), 4, "only their own");
    assert_eq!(h.stored(new), 0, "nor any message of theirs");
    assert!(!h.data("media/2.mp4").exists());
}

#[tokio::test]
async fn people_take_turns() {
    let h = harness_with(|p| set(p, "OPEN_SIGNUP", "true"), |e| e);
    for i in 1..=3 {
        h.deliver("a", reel(&format!("a{i}"), &format!("{i}"), "momos"))
            .await;
    }
    h.deliver("b", reel("b1", "9", "dosa")).await;
    let mut order = Vec::new();
    while let Some(job) = h.app.db.claim_job(now(), 60, &HashSet::new()).unwrap() {
        order.push(job.reel_id);
        h.app.db.complete_job(job.id).unwrap();
    }
    assert_eq!(order, [1, 4, 2, 3]);
}

/// Has no allowance left, then a new one.
struct UsedUp(Mutex<u32>);

#[async_trait]
impl Extractor for UsedUp {
    async fn extract(&self, _input: ExtractionInput<'_>) -> Result<Extraction, StageError> {
        let mut left = self.0.lock().unwrap();
        if *left == 0 {
            return Ok(Extraction {
                category: Category::Food,
                title: String::new(),
                summary: "seen the next day".into(),
                tags: vec![],
                keywords: vec![],
                places: vec![],
            });
        }
        *left -= 1;
        // A minute ago, so that the test need not wait for tomorrow.
        Err(StageError::Later(
            now() - 60,
            std::io::Error::other("used up").into(),
        ))
    }
}

#[tokio::test]
async fn a_used_up_allowance_puts_reels_off_instead_of_guessing() {
    let h = harness_with(|_| {}, |_| Arc::new(UsedUp(Mutex::new(8))));
    h.deliver(OWNER, reel("m1", "1", "best chowmein")).await;
    // More often than a failing job may be tried.
    for _ in 0..8 {
        assert!(worker::run_one(&h.app, 0).await.unwrap());
        assert!(h.messenger.take().is_empty());
        assert_eq!(h.get(1).status, ReelStatus::Pending);
    }
    assert!(h.work().await.is_empty());
    assert_eq!(h.get(1).summary, "seen the next day");
    assert_eq!(h.fetcher.urls.lock().unwrap().len(), 1, "downloaded once");
}

/// Answers with its name, unless it is told to fail. Can wait for the other model.
struct Model {
    name: &'static str,
    failure: fn() -> Option<StageError>,
    meet: Option<Arc<tokio::sync::Barrier>>,
    asked: Arc<Mutex<Vec<&'static str>>>,
}

#[async_trait]
impl Extractor for Model {
    async fn extract(&self, _input: ExtractionInput<'_>) -> Result<Extraction, StageError> {
        self.asked.lock().unwrap().push(self.name);
        if let Some(meet) = &self.meet {
            meet.wait().await;
        }
        match (self.failure)() {
            Some(error) => Err(error),
            None => Ok(Extraction {
                category: Category::Food,
                title: String::new(),
                summary: format!("seen by {}", self.name),
                tags: vec![],
                keywords: vec![],
                places: vec![],
            }),
        }
    }
}

type Asked = Arc<Mutex<Vec<&'static str>>>;

fn two_models(
    a: fn() -> Option<StageError>,
    b: fn() -> Option<StageError>,
    meet: Option<Arc<tokio::sync::Barrier>>,
) -> (Harness, Asked) {
    let asked = Asked::default();
    let h = harness_on(
        |_| {},
        |_| {
            [("a", a), ("b", b)]
                .map(|(name, failure)| {
                    let model = Model {
                        name,
                        failure,
                        meet: meet.clone(),
                        asked: asked.clone(),
                    };
                    Route::new(name, Arc::new(model), Arc::new(NoTranscriber))
                })
                .into()
        },
    );
    (h, asked)
}

fn used_up() -> Option<StageError> {
    let error = std::io::Error::other("used up").into();
    Some(StageError::Later(now() + 3600, error))
}

#[tokio::test]
async fn a_used_up_model_is_left_alone_while_the_other_works() {
    let (h, asked) = two_models(used_up, || None, None);
    for i in 1..=3 {
        h.deliver(OWNER, reel(&format!("m{i}"), &format!("{i}"), "momos"))
            .await;
    }
    assert!(h.work().await.is_empty());
    assert_eq!(h.get(3).summary, "seen by b");
    assert_eq!(*asked.lock().unwrap(), ["a", "b", "b", "b"]);
}

#[tokio::test]
async fn a_reel_waits_only_when_every_model_is_used_up() {
    let (h, _) = two_models(used_up, used_up, None);
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    assert!(h.work().await.is_empty());
    assert_eq!(h.get(1).status, ReelStatus::Pending);
    assert!(
        h.app
            .db
            .claim_job(now() + 3000, 60, &HashSet::new())
            .unwrap()
            .is_none()
    );
    assert!(
        h.app
            .db
            .claim_job(now() + 3700, 60, &HashSet::new())
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_model_that_fails_is_covered_at_once() {
    let down = || Some(StageError::transient(std::io::Error::other("503")));
    let (h, _) = two_models(down, || None, None);
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    assert_eq!(h.file().await, "food");
    assert_eq!(h.get(1).summary, "seen by b");
}

#[tokio::test]
async fn two_models_work_at_the_same_time() {
    // Each answers only once the other has been asked too.
    let meet = Arc::new(tokio::sync::Barrier::new(2));
    let (h, asked) = two_models(|| None, || None, Some(meet));
    for i in 1..=2 {
        h.deliver(OWNER, reel(&format!("m{i}"), &format!("{i}"), "momos"))
            .await;
    }
    let both = async { tokio::try_join!(worker::run_one(&h.app, 0), worker::run_one(&h.app, 1)) };
    let done = tokio::time::timeout(std::time::Duration::from_secs(30), both).await;
    assert_eq!(
        done.expect("one waited for the other").unwrap(),
        (true, true)
    );
    let mut asked = asked.lock().unwrap().clone();
    asked.sort_unstable();
    assert_eq!(asked, ["a", "b"]);
}

#[tokio::test]
async fn a_reel_queued_again_waits_for_the_worker_on_it() {
    let (h, _) = two_models(|| None, || None, None);
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    let other = h.app.clone();
    let taken = Arc::new(Mutex::new(None));
    let seen = taken.clone();
    *h.fetcher.during.lock().unwrap() = Some(Box::new(move || {
        other.db.requeue(1).unwrap();
        let app = other.clone();
        // The second worker, on a thread of its own.
        *seen.lock().unwrap() = Some(
            std::thread::spawn(move || {
                tokio::runtime::Runtime::new()
                    .unwrap()
                    .block_on(worker::run_one(&app, 1))
                    .unwrap()
            })
            .join()
            .unwrap(),
        );
    }));
    assert!(worker::run_one(&h.app, 0).await.unwrap());
    assert_eq!(*taken.lock().unwrap(), Some(false), "taken by both");
    assert!(worker::run_one(&h.app, 1).await.unwrap(), "still queued");
    assert_eq!(h.get(1).status, ReelStatus::Ready);
}

const ZERNIO_KEY: &str = "sk_test_0123456789";
const WAITLIST: &str = "https://gotcha.moyst.dev/join";
const WAITLIST_KEY: &str = "waitlist-0123456789";

fn on_zernio() -> Harness {
    harness_with(
        |p| {
            p.retain(|(name, _)| !name.starts_with("IG_"));
            set(p, "ZERNIO_API_KEY", ZERNIO_KEY);
            set(p, "ZERNIO_ACCOUNT_ID", "acc");
            set(p, "OPEN_SIGNUP", "true");
            set(p, "MAX_PEOPLE", "1");
            set(p, "WAITLIST_URL", WAITLIST);
            set(p, "WAITLIST_KEY", WAITLIST_KEY);
        },
        |e| e,
    )
}

fn zernio_request(object: Value, key: &str) -> Request<Body> {
    let body = json!({"id": "evt_1", "type": "message.received", "apiVersion": 2,
        "data": {"object": object}})
    .to_string();
    let sent_at = now().to_string();
    let mut secret = Sha256::new();
    secret.update(b"gotcha/zernio-webhook/v1\0");
    secret.update(key);
    let secret = hex::encode(secret.finalize());
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("evt_1.{sent_at}.{body}").as_bytes());
    let signature = STANDARD.encode(mac.finalize().into_bytes());
    Request::post("/webhook/zernio")
        .header("webhook-id", "evt_1")
        .header("webhook-timestamp", sent_at)
        .header("webhook-signature", format!("v1,{signature}"))
        .body(Body::from(body))
        .unwrap()
}

fn from(sender: &str, id: &str, text: Option<&str>, reel: Option<&str>) -> Value {
    let attachments: Vec<Value> = reel
        .map(|caption| {
            json!({"type": "ig_reel", "payload": {"title": caption, "reel_video_id": id,
                "url": "https://lookaside.fbsbx.com/ig_messaging_cdn/?asset_id=1"}})
        })
        .into_iter()
        .collect();
    json!({"id": id, "conversationId": "c1", "accountId": "acc", "platform": "instagram",
        "direction": "incoming", "message": text, "senderId": sender, "attachments": attachments})
}

#[tokio::test]
async fn a_stranger_joins_by_writing_until_there_is_no_room() {
    let h = on_zernio();
    let say = async |message: Value| {
        let answer = h.request(zernio_request(message, ZERNIO_KEY)).await;
        assert_eq!(answer.status, StatusCode::OK);
        h.app.flush_deliveries().await;
        h.messenger.take()
    };
    let said = say(from("777", "a1", Some("hi there"), None)).await;
    assert!(said[0].starts_with("Hi, I'm gotcha. Share"), "{said:?}");
    assert!(
        said[0].ends_with("\n\nPlease don't forget to follow @gotcha.on."),
        "{said:?}"
    );
    let said = say(from("777", "a2", None, Some("best momos in delhi"))).await;
    assert!(said.is_empty(), "{said:?}");
    assert_eq!(h.file().await, "food");
    for (id, words) in [
        ("a3", "Find momos"),
        ("a4", "/find momos"),
        ("a5", "search momos"),
    ] {
        let said = say(from("777", id, Some(words), None)).await;
        assert!(said[0].contains("\n1. "), "{words}: {said:?}");
    }
    assert_eq!(say(from("777", "a6", Some("hi"), None)).await.len(), 1);

    // One place, and it is taken.
    let said = say(from("888", "b1", None, Some("goa beach"))).await;
    assert!(said[0].starts_with("gotcha is full for now"), "{said:?}");
    assert!(
        say(from("888", "b2", Some("hello?"), None))
            .await
            .is_empty()
    );
    assert_eq!(
        (h.total(), h.stored("888")),
        (1, 0),
        "nothing of theirs is kept"
    );
    say(from("777", "a7", Some("forget me yes"), None)).await;
    let said = say(from("888", "b3", None, Some("goa beach"))).await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("Hi, I'm gotcha."), "{said:?}");
    assert_eq!(h.file().await, "travel");
}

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
    assert_greeted(&said);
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

#[tokio::test]
async fn a_list_comes_with_cards_and_is_picked_from_by_number() {
    let h = harness_with(|p| set(p, "OPEN_LINKS", "true"), |e| e);
    let link = |i: usize| format!("https://www.instagram.com/reel/R{i}/");
    for i in 1..=3 {
        let text = format!("momos stall {i} {}", link(i));
        h.say(&format!("m{i}"), &text).await;
    }
    h.work().await;

    let said = h.say("a1", "/find food").await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].starts_with("3 saved in food, newest today\n\n1. "),
        "{said:?}"
    );
    assert!(!said[0].contains("Send more"), "{said:?}");
    assert!(!said[0].contains("http"), "{said:?}");

    let cards = h.messenger.cards.lock().unwrap().clone();
    let links: Vec<_> = cards.iter().map(|c| c.link.clone()).collect();
    assert_eq!(
        links,
        [link(3), link(2), link(1)],
        "in the order of the list"
    );
    assert!(cards[0].subtitle.starts_with("food, "), "{cards:?}");
    assert_eq!(
        cards[0].picture.as_deref(),
        Some("https://x.fbcdn.net/cover.jpg")
    );
    assert_eq!(cards[1].picture, None, "only from Instagram's own servers");

    // What it is, then the link alone, which Instagram turns into a preview.
    let said = h.say("a2", "2").await;
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[0].contains("food, saved today, #2"), "{said:?}");
    assert_eq!(said[1], link(2));
    let said = h.say("a3", "9").await;
    assert_eq!(said, ["The last list has 3 reels."]);
    h.say("a4", "delete 3").await;
    assert_eq!(h.say("a5", "1").await, ["That one is deleted."]);

    // The list goes with everything else.
    h.say("a6", "forget me yes").await;
    assert_eq!(h.app.db.kv_get(&format!("list:{OWNER}")).unwrap(), None);
}

#[tokio::test]
async fn more_goes_on_where_the_last_list_ended() {
    let h = harness();
    let none = h.say("a0", "more").await;
    assert!(none[0].starts_with("There is no list"), "{none:?}");
    for i in 1..=12 {
        let caption = format!("momos stall {i}");
        h.deliver(OWNER, reel(&format!("m{i}"), &format!("{i}"), &caption))
            .await;
    }
    h.work().await;

    for (id, ask, headers) in [
        (
            "b",
            "food",
            [
                "12 saved in food, newest today",
                "6 to 10 of 12 saved in food",
                "11 to 12 of 12 saved in food",
            ],
        ),
        (
            "c",
            "/find momos",
            ["The 5 closest to momos", "More for momos", "More for momos"],
        ),
    ] {
        let mut listed = Vec::new();
        for (page, header) in headers.iter().enumerate() {
            let text = if page == 0 { ask } else { "Show more" };
            let said = h.say(&format!("{id}{page}"), text).await;
            assert!(said[0].starts_with(&format!("{header}\n\n")), "{said:?}");
            assert_eq!(said[0].contains("Send more"), page < 2, "{said:?}");
            let lines = said[0].lines().filter(|line| line.contains(". "));
            listed.extend(lines.map(str::to_string));
        }
        assert_eq!(listed.len(), 12, "{listed:?}");
        for (number, line) in (1..).zip(&listed) {
            assert!(line.starts_with(&format!("{number}. ")), "{listed:?}");
        }
        let names: HashSet<_> = listed.iter().filter_map(|l| l.split_once(". ")).collect();
        let names: HashSet<_> = names.into_iter().map(|(_, name)| name).collect();
        assert_eq!(names.len(), 12, "each once: {listed:?}");
        let said = h.say(&format!("{id}end"), "more").await;
        assert_eq!(said, ["That was all of them."]);
    }
}

#[tokio::test]
async fn only_find_searches_and_talk_is_greeted_once() {
    let h = harness();
    let said = h.say("a1", "momos").await;
    assert!(said[0].starts_with("Hi, I'm gotcha."), "{said:?}");
    assert_eq!(said[0].matches("follow @gotcha.on").count(), 1, "{said:?}");
    h.deliver(OWNER, reel("m1", "1", "Paneer tikka stall"))
        .await;
    assert_eq!(h.file().await, "food");

    // Then one hint a day, and nothing more.
    let said = h.say("a2", "what did i send").await;
    assert!(
        said[0].starts_with("Share a new reel to save it"),
        "{said:?}"
    );
    assert!(!said[0].contains("follow"), "{said:?}");
    let example = said[0].lines().find(|line| line.starts_with("find "));
    let found = h.say("a3", example.unwrap()).await;
    assert!(found[0].starts_with("1 found for "), "{found:?}");
    for (id, text) in [("a4", "ahh i see"), ("a5", "paneer"), ("a6", "hi")] {
        assert!(h.say(id, text).await.is_empty(), "{text}");
    }
    assert!(!h.say("a7", "help").await.is_empty());
}

#[tokio::test]
async fn whoever_starts_with_reels_is_greeted_once_and_then_left_in_peace() {
    let h = harness_with(
        |p| {
            set(p, "OPEN_SIGNUP", "true");
            set(p, "DAILY_LIMIT", "3");
        },
        |e| e,
    );
    let said = h.deliver("777", reel("m1", "1", "Paneer tikka")).await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("Hi, I'm gotcha."), "{said:?}");
    assert!(said[0].contains("type find and what you remember"));
    // More of them, one twice, and one that says nothing.
    for (mid, id, words) in [("m2", "2", "Chilli momos"), ("m3", "2", "Chilli momos")] {
        let said = h.deliver("777", reel(mid, id, words)).await;
        assert!(said.is_empty(), "{said:?}");
    }
    assert!(h.work().await.is_empty());
    assert_eq!(h.total(), 2);
    // The limit is a failure, but one that is told once.
    let said = h.deliver("777", reel("m4", "4", "Goa beach")).await;
    assert!(said[0].contains("3 reels a day is the most"), "{said:?}");
    assert!(h.deliver("777", reel("m5", "5", "Ooty")).await.is_empty());
}

#[tokio::test]
async fn whoever_joined_earlier_is_not_greeted_again() {
    let h = harness_with(|p| set(p, "OPEN_SIGNUP", "true"), |e| e);
    h.app.db.join("777", now() - 3600, 50).unwrap();
    let text = |mid: &str, t: &str| json!({ "mid": mid, "text": t });
    let said = h.deliver("777", text("t1", "Ahhh i see")).await;
    assert!(said[0].starts_with("Share a reel with me"), "{said:?}");
    assert!(h.deliver("777", text("t2", "ok")).await.is_empty());
}

#[tokio::test]
async fn everybody_counts_their_reels_from_one() {
    let h = harness_with(|p| set(p, "OPEN_SIGNUP", "true"), |e| e);
    for (who, id) in [(OWNER, 1), ("777", 2), (OWNER, 3), ("777", 4), ("777", 5)] {
        let words = format!("momos stall {id}");
        h.deliver(who, reel(&format!("m{id}"), &format!("{id}"), &words))
            .await;
    }
    h.work().await;
    let mut asked = 0;
    let mut ask = async |who: &str, text: &str| {
        asked += 1;
        let message = json!({ "mid": format!("q{asked}"), "text": text });
        h.deliver(who, message).await.join("\n")
    };
    assert!(
        ask("777", "info 1")
            .await
            .contains("stall 2\nfood, saved today, #1")
    );
    assert!(
        ask(OWNER, "info 2")
            .await
            .contains("stall 3\nfood, saved today, #2")
    );
    assert_eq!(ask(OWNER, "info 3").await, "No reel #3.");
    // One that is deleted leaves the numbers of the others alone.
    assert_eq!(ask("777", "delete 2").await, "Deleted #2.");
    assert_eq!(h.app.db.library("777").stats().unwrap().total, 2);
    assert_eq!(ask("777", "recat 3 travel").await, "#3 is now travel.");
    assert_eq!(h.get(5).category, Category::Travel);
    assert_eq!(h.get(3).category, Category::Food, "the third one of all");
    h.deliver("777", reel("m6", "6", "momos stall 6")).await;
    assert_eq!(h.get(6).number, 4);
    // Only the operator is told about everybody.
    assert!(
        ask(OWNER, "stats")
            .await
            .ends_with("Everybody together: 5 reels, 1 people.")
    );
    assert!(!ask("777", "stats").await.contains("Everybody"));
}

#[tokio::test]
async fn a_folder_the_model_made_works_like_the_others() {
    let pets = Category::own("pets").unwrap();
    let (h, _) = looking(pets);
    assert_eq!(h.say("a0", "find pets").await.len(), 1);
    h.deliver(OWNER, reel("m1", "1", "Two sleepy beagles"))
        .await;
    assert_eq!(h.file().await, "pets");
    for (id, text) in [
        ("a1", "pets"),
        ("a2", "find pets"),
        ("a3", "find sleepy pets"),
    ] {
        let said = h.say(id, text).await;
        assert!(said[0].contains("\n1. "), "{text}: {said:?}");
    }
    assert!(h.say("a4", "stats").await[0].contains("\npets: 1"));
    let said = h.say("a5", "recat 1 eats").await;
    assert!(said[0].ends_with("missed this, pets."), "{said:?}");
    assert_eq!(h.say("a6", "recat 1 food").await, ["#1 is now food."]);
    // It lasts as long as something is in it.
    assert!(h.say("a7", "recat 1 pets").await[0].starts_with("There is no category"));
}

#[tokio::test]
async fn there_are_only_so_many_folders_of_their_own() {
    let (h, _) = looking(Category::own("pets").unwrap());
    for n in 0..10u8 {
        let name = format!("folder {}", char::from(b'a' + n));
        let id = i64::from(n) + 1;
        h.deliver(OWNER, reel(&format!("m{id}"), &format!("{id}"), "beagle"))
            .await;
        h.work().await;
        let folder = Category::own(&name).unwrap();
        assert!(h.app.db.set_category(id, folder).unwrap());
    }
    h.deliver(OWNER, reel("m11", "11", "One more beagle")).await;
    assert_eq!(h.file().await, "other");
}

#[tokio::test]
async fn people_who_are_not_in_get_the_waitlist_once_a_day() {
    const STRANGER: &str = "888";
    let h = harness_with(
        |p| {
            set(p, "WAITLIST_URL", WAITLIST);
            set(p, "WAITLIST_KEY", WAITLIST_KEY);
        },
        |e| e,
    );
    let gone = json!({ "mid": "s0", "is_deleted": true });
    assert!(h.deliver(STRANGER, gone).await.is_empty());
    let said = h.deliver(STRANGER, reel("s1", "1", "momos")).await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("1. Follow @gotcha.on\n2. Join the waitlist"),
        "{said:?}"
    );
    assert!(said[0].ends_with(WAITLIST), "{said:?}");
    let again = json!({ "mid": "s2", "text": "find momos" });
    assert!(h.deliver(STRANGER, again).await.is_empty());
    assert_eq!((h.total(), h.stored(STRANGER)), (0, 0));

    // Off unless it is set.
    let h = harness();
    let hello = json!({ "mid": "s1", "text": "hi" });
    assert!(h.deliver(STRANGER, hello).await.is_empty());
}

#[tokio::test]
async fn only_the_end_of_a_failure_is_reported() {
    let h = harness();
    let timeout = || StageError::transient(std::io::Error::other("timeout"));
    let bad = h.dir.path().join("bad.bin");
    std::fs::write(&bad, b"\0\0\0\x18ftypisomgarbagegarbage").unwrap();
    *h.fetcher.picture.lock().unwrap() = Some(bad);
    h.deliver(OWNER, reel("m1", "1", "")).await;
    let mut said = Vec::new();
    for attempt in 1..=worker::MAX_ATTEMPTS {
        if attempt < worker::MAX_ATTEMPTS {
            h.fetcher.failures.lock().unwrap().push_back(timeout());
        }
        // As if its delay had passed.
        let later = now() + 100_000;
        let job = h.app.db.claim_job(later, 60, &HashSet::new()).unwrap();
        worker::run_job(&h.app, job.unwrap(), 0).await.unwrap();
        said.push(h.messenger.take());
    }
    let counts: Vec<_> = said.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 0, 0, 1], "{said:?}");
    assert!(said[4][0].starts_with("Unable to save"), "{said:?}");
}

#[tokio::test]
async fn every_picture_of_a_pasted_post_is_looked_at() {
    let (h, eyes) = looking(Category::Travel);
    let picture = h.dir.path().join("one.jpg");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=640x640",
            "-frames:v",
            "1",
        ],
        &picture,
    );
    *h.fetcher.picture.lock().unwrap() = Some(picture);
    let at = |i: usize| format!("https://x.fbcdn.net/{i}.jpg");
    h.opener.answers.lock().unwrap().push_back(Ok(Opened {
        media_url: Some(at(1)),
        others: vec![at(2), "https://evil.example/3.jpg".into(), at(4)],
        caption: "Three places".into(),
    }));
    h.say("m1", "https://www.instagram.com/p/AbC123/").await;
    assert_eq!(h.file().await, "travel");
    assert_eq!(*h.fetcher.urls.lock().unwrap(), [at(1), at(2), at(4)]);
    assert_eq!(eyes.seen.lock().unwrap()[0].0, 3);
    assert!(!h.data("media/1.part").exists());
}

#[tokio::test]
async fn shared_posts_are_ignored() {
    let h = harness();
    for (id, kind) in [("p1", "ig_post"), ("p2", "post"), ("p3", "share")] {
        let post = json!({ "mid": id, "attachments": [{ "type": kind, "payload": {
            "title": "linen shirts sale",
            "url": "https://lookaside.fbsbx.com/ig_messaging_cdn/?asset_id=9",
        }}]});
        assert!(h.deliver(OWNER, post).await.is_empty(), "{kind}");
    }
    assert_eq!(h.total(), 0);
}

/// A bot that asks Zernio and the waitlist, and the server that answers for both.
async fn asking() -> (Harness, Arc<Zernio>, MockServer) {
    asking_with(|_| {}).await
}

async fn asking_with(
    change: impl Fn(&mut Vec<(&'static str, String)>),
) -> (Harness, Arc<Zernio>, MockServer) {
    let server = MockServer::start().await;
    let h = harness_with(
        |p| {
            p.retain(|(name, _)| !name.starts_with("IG_"));
            set(p, "ZERNIO_API_KEY", ZERNIO_KEY);
            set(p, "ZERNIO_ACCOUNT_ID", "acc");
            set(p, "ZERNIO_BASE_URL", &server.uri());
            set(p, "WAITLIST_URL", &format!("{}/join", server.uri()));
            set(p, "WAITLIST_KEY", WAITLIST_KEY);
            change(p);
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
        let asked = server.received_requests().await.unwrap();
        let of_zernio = asked.iter().filter(|r| r.url.path() != "/waitlist/has");
        let expected = if second == 1 { 2 } else { 1 };
        assert_eq!(of_zernio.count(), expected, "message {second}");
    }
    assert_eq!(said, 1);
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

/// Somebody whose username is or is not on the waitlist, as the site says.
struct Newcomer {
    h: Harness,
    zernio: Arc<Zernio>,
    server: MockServer,
    messages: Vec<Value>,
    on_list: ResponseTemplate,
}

impl Newcomer {
    async fn new(change: impl Fn(&mut Vec<(&'static str, String)>)) -> Self {
        let (h, zernio, server) = asking_with(change).await;
        Self {
            h,
            zernio,
            server,
            messages: Vec::new(),
            on_list: Self::answer(false),
        }
    }

    fn answer(on: bool) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({ "on": on }))
    }

    /// The bot looks after the chat changed at this second. Returns what it said, and how
    /// often it asked the site.
    async fn look(&self, second: u32) -> (Vec<String>, usize) {
        self.server.reset().await;
        let mut chat = chat("c1", "888", &Self::at(second));
        chat["participantUsername"] = json!("Momo.Lover");
        answers(
            &self.server,
            "/conversations",
            200,
            json!({ "data": [chat] }),
        )
        .await;
        let newest_first: Vec<_> = self.messages.iter().rev().collect();
        let messages = json!({ "data": newest_first });
        answers(&self.server, "/conversations/c1/messages", 200, messages).await;
        Mock::given(method("POST"))
            .and(path("/waitlist/has"))
            .and(wiremock::matchers::bearer_token(WAITLIST_KEY))
            .and(wiremock::matchers::body_json(
                json!({ "username": "momo.lover" }),
            ))
            .respond_with(self.on_list.clone())
            .mount(&self.server)
            .await;
        inbox::look(&self.h.app, &self.zernio).await.unwrap();
        self.h.app.flush_deliveries().await;
        let asked = self.server.received_requests().await.unwrap();
        let of_site = asked.iter().filter(|r| r.url.path() == "/waitlist/has");
        (self.h.messenger.take(), of_site.count())
    }

    fn at(second: u32) -> String {
        format!("2026-01-02T10:00:{second:02}.000Z")
    }

    async fn write(
        &mut self,
        second: u32,
        text: Option<&str>,
        reel: Option<&str>,
    ) -> (Vec<String>, usize) {
        let mut message = from("888", &format!("m{second}"), text, reel);
        message["sentAt"] = json!(Self::at(second));
        self.messages.push(message);
        self.look(second).await
    }

    fn people(&self) -> usize {
        self.h.app.db.people().unwrap().len()
    }
}

#[tokio::test]
async fn whoever_is_on_the_waitlist_is_let_in() {
    let mut new = Newcomer::new(|_| {}).await;
    let (said, _) = new.write(1, Some("hi"), None).await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("1. Follow @gotcha.on\n2. Join the waitlist with your Instagram username"),
        "{said:?}"
    );
    // Once a day, also when the bot's own answer changes the chat.
    assert_eq!(new.look(2).await, (vec![], 1));
    assert_eq!(new.write(3, Some("hello?"), None).await, (vec![], 1));
    assert_eq!(new.write(4, None, Some("goa beach")).await, (vec![], 1));
    assert_eq!((new.people(), new.h.total()), (0, 0));

    // One greeting, however much they wrote before.
    new.on_list = Newcomer::answer(true);
    let (said, _) = new.write(5, Some("hi"), None).await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("Hi, I'm gotcha. Share"), "{said:?}");
    assert!(said[0].ends_with("Please don't forget to follow @gotcha.on."));
    assert_eq!((new.people(), new.h.total()), (1, 0));

    // From here on the site is not asked.
    let (said, asked) = new.write(6, None, Some("best momos in delhi")).await;
    assert_eq!((said.len(), asked), (0, 0));
    assert_eq!(new.h.file().await, "food");

    // Forgetting is not undone by the bot's own answer, only by writing again.
    new.write(7, Some("forget me yes"), None).await;
    assert_eq!(new.look(8).await, (vec![], 1));
    assert_eq!((new.people(), new.h.total()), (0, 0));
    assert_eq!(new.write(9, Some("hi"), None).await.0.len(), 1);
    assert_eq!(new.people(), 1);
}

#[tokio::test]
async fn being_on_the_waitlist_is_enough_for_the_first_message() {
    let mut new = Newcomer::new(|_| {}).await;
    new.on_list = Newcomer::answer(true);
    let (said, _) = new.write(1, None, Some("best momos in delhi")).await;
    assert_greeted(&said);
    assert_eq!(new.h.file().await, "food");
}

#[tokio::test]
async fn the_waitlist_makes_no_room_when_all_places_are_taken() {
    let mut new = Newcomer::new(|p| set(p, "MAX_PEOPLE", "0")).await;
    new.on_list = Newcomer::answer(true);
    let (said, _) = new.write(1, None, Some("goa beach")).await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("gotcha is full for now"), "{said:?}");
    assert_eq!(new.write(2, Some("hi"), None).await.0.len(), 0);
    assert_eq!((new.people(), new.h.total()), (0, 0));
}

#[tokio::test]
async fn a_waitlist_that_does_not_answer_is_asked_again() {
    let mut new = Newcomer::new(|_| {}).await;
    new.on_list = ResponseTemplate::new(503);
    assert_eq!(new.write(1, Some("hi"), None).await, (vec![], 1));
    new.on_list = Newcomer::answer(true);
    let (said, _) = new.look(1).await;
    assert!(said[0].starts_with("Hi, I'm gotcha. Share"), "{said:?}");

    // With a wrong key it never will, so they are told about the list.
    let mut new = Newcomer::new(|_| {}).await;
    new.on_list = ResponseTemplate::new(401);
    let (said, _) = new.write(1, Some("hi"), None).await;
    assert!(said[0].contains("Join the waitlist"), "{said:?}");
}
