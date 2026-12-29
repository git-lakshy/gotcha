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

use reel_watcher::{
    app::{App, Services},
    config::{Config, LlmProvider, Secret},
    db::Db,
    error::StageError,
    instagram::{
        Card, Messenger, inbox,
        meta::RefreshedToken,
        public::{LinkOpener, Opened},
        token::{self, TokenRefresher},
        zernio::Zernio,
    },
    models::{
        Extractor, build_extractor,
        routes::Route,
        speech::{NoTranscriber, Transcriber},
    },
    saving::{
        download::{Downloaded, Fetcher, MediaType},
        files, worker,
    },
    server as web,
    types::{Category, ExtractedPlace, Extraction, ExtractionInput, ReelStatus, now},
};

mod chat;
mod command_line;
mod models;
mod people;
mod saving;
mod server;
mod zernio;

const APP_SECRET: &str = "test-app-secret";

const VERIFY_TOKEN: &str = "test-verify-token";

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
        ("LLM_PROVIDER", "heuristic".into()),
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
    let db = Db::open(&data.join("reel-watcher.db")).unwrap();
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
        fetcher: fetcher.clone(),
        routes: routes(rules()),
        fallback: rules(),
    };
    let app = App::new(config, db, services);
    Harness {
        router: web::router(app.clone()),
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

    async fn ask(&self, method: &str, uri: &str) -> Answer {
        let request = Request::builder().method(method).uri(uri);
        self.request(request.body(Body::empty()).unwrap()).await
    }

    fn data(&self, rel: &str) -> PathBuf {
        self.dir.path().join("data").join(rel)
    }

    fn total(&self) -> u64 {
        self.app.db.stats().unwrap().total
    }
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

impl Harness {
    /// How many stored values contain `needle`, in any table.
    fn stored(&self, needle: &str) -> usize {
        let db = rusqlite::Connection::open(self.data("reel-watcher.db")).unwrap();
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

    fn get(&self, id: i64) -> reel_watcher::types::Reel {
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

const ZERNIO_KEY: &str = "sk_test_0123456789";

fn on_zernio() -> Harness {
    harness_with(
        |p| {
            p.retain(|(name, _)| !name.starts_with("IG_"));
            set(p, "ZERNIO_API_KEY", ZERNIO_KEY);
            set(p, "ZERNIO_ACCOUNT_ID", "acc");
            p.retain(|(name, _)| *name != "ALLOWED_SENDER_IDS");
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
    secret.update(b"reel-watcher/zernio-webhook/v1\0");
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
