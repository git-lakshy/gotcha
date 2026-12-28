use std::{
    collections::HashMap,
    future::Future,
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, FromRequest, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf},
    net::TcpListener,
    sync::watch,
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Sleep,
};

use crate::{
    instagram::verify_signature,
    types::now,
    zernio::{self, Delivery},
};

use super::{App, api, blocking, bot, files, web};

pub const MAX_WEBHOOK_BYTES: usize = 256 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Anyone can make a webhook be read, since the signature covers the whole body;
/// so reading is quick to give up and has room for far more than are processed.
const WEBHOOK_READ_TIMEOUT: Duration = Duration::from_secs(5);
const WEBHOOK_READS: usize = 384;
const WEBHOOK_CONCURRENCY: usize = 64;
const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(10);
const HEADER_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CONNECTIONS: usize = 512;
const OTHER_CONCURRENCY: usize = 32;
/// The public pages have room of their own, so visitors cannot use up the API's.
const PAGE_CONCURRENCY: usize = 64;
const HEALTH_CONCURRENCY: usize = 4;
const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
const MEDIA_STREAMS: usize = 8;
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// What one connection may cost, so that clients which never read cannot keep
/// theirs for ever.
#[derive(Debug, Clone, Copy)]
struct ConnectionLimits {
    /// Longest wait for a client to make room for more of a response.
    write_stall: Duration,
    lifetime: Duration,
    /// Extra time for a request still running when the lifetime ends.
    grace: Duration,
}

const CONNECTION_LIMITS: ConnectionLimits = ConnectionLimits {
    write_stall: Duration::from_secs(30),
    lifetime: Duration::from_secs(10 * 60),
    grace: Duration::from_secs(30),
};

/// Compares in constant time. Hashing first hides the length too.
pub fn secrets_match(given: &str, expected: &str) -> bool {
    Sha256::digest(given.as_bytes())
        .ct_eq(&Sha256::digest(expected.as_bytes()))
        .into()
}

pub fn router(app: Arc<App>) -> Router {
    // Separate limits, so that traffic on public routes cannot starve webhooks.
    let gates = WebhookGates {
        reading: Arc::new(Semaphore::new(WEBHOOK_READS)),
        working: Arc::new(Semaphore::new(WEBHOOK_CONCURRENCY)),
    };
    let zernio_gates = gates.clone();
    let webhook = Router::new()
        .route(
            "/webhook",
            get(verify_webhook)
                .post(move |state, request| receive_webhook(state, request, gates.clone())),
        )
        .route(
            "/webhook/zernio",
            post(move |state, request| receive_zernio(state, request, zernio_gates.clone())),
        )
        .layer(DefaultBodyLimit::max(MAX_WEBHOOK_BYTES));
    let streams = Arc::new(Semaphore::new(MEDIA_STREAMS));
    let other = Router::new()
        .route(
            "/media/{id}",
            get(move |state, method, id, query| {
                media(state, method, id, query, Arc::clone(&streams))
            }),
        )
        .nest("/api", api::router(&app))
        .nest("/app/api", web::api(&app))
        .merge(web::waitlist())
        .layer(middleware::from_fn_with_state(
            Gate::new(OTHER_CONCURRENCY, REQUEST_TIMEOUT),
            limit,
        ));
    let pages = web::pages().layer(middleware::from_fn_with_state(
        Gate::new(PAGE_CONCURRENCY, REQUEST_TIMEOUT),
        limit,
    ));
    let probe = Router::new()
        .route("/health", get(health))
        .layer(middleware::from_fn_with_state(
            Gate::new(HEALTH_CONCURRENCY, HEALTH_TIMEOUT),
            limit,
        ));
    webhook
        .merge(other)
        .merge(pages)
        .merge(probe)
        .layer(middleware::map_response(security_headers))
        .with_state(app)
}

async fn health(State(app): State<Arc<App>>) -> Response {
    match blocking(&app, |app| app.db.ping()).await {
        Ok(()) => "ok".into_response(),
        Err(e) => {
            tracing::error!(error = %app.redact(format!("{e:#}")), "health check failed");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

#[derive(Clone)]
struct Gate {
    slots: Arc<Semaphore>,
    timeout: Duration,
}

impl Gate {
    fn new(slots: usize, timeout: Duration) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(slots)),
            timeout,
        }
    }
}

async fn limit(State(gate): State<Gate>, request: Request, next: Next) -> Response {
    let Ok(_permit) = gate.slots.try_acquire() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::time::timeout(gate.timeout, next.run(request))
        .await
        .unwrap_or_else(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())
}

/// Routes may set their own caching and content policy; the rest get the
/// strictest of both.
async fn security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        // Browsers ignore this over plain HTTP, so local use is unaffected.
        (header::STRICT_TRANSPORT_SECURITY, "max-age=31536000"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; frame-ancestors 'none'",
        ),
    ] {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    response
}

/// Meta's subscription handshake.
async fn verify_webhook(
    State(app): State<Arc<App>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(instagram) = app
        .config
        .instagram
        .as_ref()
        .and_then(|i| i.webhook.as_ref())
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let param = |name: &str| params.get(name).map(String::as_str).unwrap_or_default();
    let token_ok = secrets_match(param("hub.verify_token"), instagram.verify_token.expose());
    if param("hub.mode") == "subscribe" && token_ok {
        // A plain `String` is served as text/plain.
        param("hub.challenge").to_string().into_response()
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

#[derive(Clone)]
struct WebhookGates {
    reading: Arc<Semaphore>,
    working: Arc<Semaphore>,
}

fn signature_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// Everything that must survive a crash is stored before the answer; replies go
/// out afterwards. A 5xx makes Meta deliver again.
///
/// A processing slot is taken only once the signature has been checked, so
/// unsigned requests cannot occupy one.
async fn receive_webhook(
    State(app): State<Arc<App>>,
    request: Request,
    gates: WebhookGates,
) -> Response {
    let Some(instagram) = app
        .config
        .instagram
        .as_ref()
        .and_then(|i| i.webhook.as_ref())
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // Without one there is no point in reading the body at all.
    let Some(signature) = signature_header(request.headers()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let (body, reading) = match read_webhook(request, &gates).await {
        Ok(read) => read,
        Err(refusal) => return refusal,
    };
    let secret = instagram.app_secret.expose().as_bytes();
    if !verify_signature(secret, Some(&signature), &body) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    drop(reading);
    store_webhook(app, body, &gates).await
}

async fn read_webhook(
    request: Request,
    gates: &WebhookGates,
) -> Result<(Bytes, OwnedSemaphorePermit), Response> {
    let Ok(reading) = Arc::clone(&gates.reading).try_acquire_owned() else {
        return Err(StatusCode::SERVICE_UNAVAILABLE.into_response());
    };
    let read = tokio::time::timeout(WEBHOOK_READ_TIMEOUT, Bytes::from_request(request, &()));
    match read.await {
        Ok(Ok(body)) => Ok((body, reading)),
        Ok(Err(rejection)) => Err(rejection.into_response()),
        Err(_) => Err(StatusCode::REQUEST_TIMEOUT.into_response()),
    }
}

/// The same for messages that come by way of Zernio.
async fn receive_zernio(
    State(app): State<Arc<App>>,
    request: Request,
    gates: WebhookGates,
) -> Response {
    let (Some(config), Some(client)) = (&app.config.zernio, &app.services.zernio) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let [Some(id), Some(sent_at), Some(signature)] =
        ["webhook-id", "webhook-timestamp", "webhook-signature"].map(|name| {
            let value = request.headers().get(name)?.to_str().ok()?;
            Some(value.to_string())
        })
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let (body, reading) = match read_webhook(request, &gates).await {
        Ok(read) => read,
        Err(refusal) => return refusal,
    };
    if !zernio::verify(&config.api_key, &id, &sent_at, &signature, &body) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    drop(reading);
    let message = match zernio::translate(&body, config.account_id.as_deref()) {
        Ok(Delivery::Message(message)) => message,
        Ok(Delivery::CutShort {
            conversation,
            message,
            sender,
        }) => match client.fetch(&conversation, &message, &sender).await {
            Ok(Some(message)) => message,
            Ok(None) => {
                tracing::warn!("a long message could not be found again");
                return "OK".into_response();
            }
            Err(e) => {
                tracing::warn!(error = %app.redact(e), "could not fetch a long message");
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
        },
        Ok(Delivery::Other) => return "OK".into_response(),
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    store_webhook(app, message.to_string().into(), &gates).await
}

async fn store_webhook(app: Arc<App>, body: Bytes, gates: &WebhookGates) -> Response {
    let Ok(working) = Arc::clone(&gates.working).try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // Off the runtime: it scans and writes the database under a lock. Replies are
    // started there too, so that they survive this request timing out.
    let redactor = Arc::clone(&app);
    let task = tokio::task::spawn_blocking(move || {
        let _working = working;
        let (replies, ok) = bot::ingest(&app, &body)?;
        // Sent even after a failure: the events that succeeded will not repeat them.
        app.spawn_delivery(replies);
        anyhow::Ok(ok)
    });
    match tokio::time::timeout(WEBHOOK_TIMEOUT, task).await {
        Ok(Ok(Ok(true))) => "EVENT_RECEIVED".into_response(),
        Ok(Ok(Ok(false))) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        Ok(Ok(Err(e))) => {
            tracing::error!(error = %redactor.redact(format!("{e:#}")), "could not store a webhook");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Ok(Err(e)) => {
            tracing::error!(error = %e, "handling a webhook crashed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn media(
    State(app): State<Arc<App>>,
    method: Method,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    streams: Arc<Semaphore>,
) -> Response {
    let Some(signer) = &app.signer else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let id = id.parse::<i64>().ok();
    let exp = params.get("exp").and_then(|v| v.parse::<i64>().ok());
    let signature = params.get("sig").map(String::as_str).unwrap_or_default();
    let (Some(id), Some(exp)) = (id, exp) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if !signer.verify(id, exp, signature, now()) {
        return StatusCode::FORBIDDEN.into_response();
    }

    let recorded = match blocking(&app, move |app| app.db.get_reel(id)).await {
        Ok(reel) => reel.and_then(|r| r.video_path),
        Err(e) => {
            tracing::error!(error = %app.redact(format!("{e:#}")), "could not look up media");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let Some(recorded) = recorded else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let data = &app.config.data_dir;
    // The compressed copy, when one was needed, stands in for the original.
    let Some(path) =
        files::resolve(data, &files::send_rel(id)).or_else(|| files::resolve(data, &recorded))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(content_type) = files::content_type(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(file) = tokio::fs::File::open(&path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(length) = file.metadata().await.map(|m| m.len()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let headers = [
        (header::CONTENT_TYPE, content_type.to_string()),
        (header::CONTENT_LENGTH, length.to_string()),
    ];
    if method == Method::HEAD {
        return (headers, Body::empty()).into_response();
    }
    let Ok(permit) = streams.try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    (headers, file_body(file, length, permit)).into_response()
}

/// Streams exactly `length` bytes, holding the permit until the client has them.
fn file_body(file: tokio::fs::File, length: u64, permit: OwnedSemaphorePermit) -> Body {
    let state = (file.take(length), permit);
    Body::from_stream(futures_util::stream::try_unfold(
        state,
        |(mut file, permit)| async move {
            let mut chunk = vec![0; 64 * 1024];
            let read = file.read(&mut chunk).await?;
            chunk.truncate(read);
            Ok::<_, std::io::Error>((read > 0).then(|| (Bytes::from(chunk), (file, permit))))
        },
    ))
}

struct StallGuard<S> {
    inner: S,
    limit: Duration,
    stalled: Option<Pin<Box<Sleep>>>,
}

impl<S> StallGuard<S> {
    fn new(inner: S, limit: Duration) -> Self {
        Self {
            inner,
            limit,
            stalled: None,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for StallGuard<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for StallGuard<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let written = Pin::new(&mut this.inner).poll_write(cx, buf);
        if written.is_ready() {
            this.stalled = None;
            return written;
        }
        let limit = this.limit;
        let stalled = this
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        match stalled.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::ErrorKind::TimedOut.into())),
            Poll::Pending => Poll::Pending,
        }
    }

    // Neither says anything about the client: a TCP flush is always ready.
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

pub async fn serve(app: Arc<App>, listener: TcpListener, shutdown: impl Future<Output = ()>) {
    serve_within(app, listener, shutdown, CONNECTION_LIMITS).await;
}

async fn serve_within(
    app: Arc<App>,
    listener: TcpListener,
    shutdown: impl Future<Output = ()>,
    limits: ConnectionLimits,
) {
    let router = router(app);
    let (stop, stopping) = watch::channel(false);
    let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    tokio::pin!(shutdown);
    loop {
        let accept = async {
            let permit = Arc::clone(&connections).acquire_owned().await;
            (permit, listener.accept().await)
        };
        let (permit, accepted) = tokio::select! {
            accepted = accept => accepted,
            () = &mut shutdown => break,
        };
        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(e) => {
                // Usually out of file descriptors; spinning would not help.
                tracing::warn!(error = %e, "could not accept a connection");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        // The timer is what makes the header timeout apply, against slow clients.
        let connection = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(HEADER_TIMEOUT)
            .serve_connection(
                TokioIo::new(StallGuard::new(stream, limits.write_stall)),
                TowerToHyperService::new(router.clone()),
            );
        let mut stopping = stopping.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let mut connection = std::pin::pin!(connection);
            let ended = tokio::select! {
                result = connection.as_mut() => Some(result),
                () = tokio::time::sleep(limits.lifetime) => None,
                _ = stopping.changed() => None,
            };
            // Out of time: finish the request in hand, then close.
            let result = match ended {
                Some(result) => result,
                None => {
                    connection.as_mut().graceful_shutdown();
                    match tokio::time::timeout(limits.grace, connection).await {
                        Ok(result) => result,
                        Err(_) => {
                            tracing::debug!("cut off a connection that would not finish");
                            return;
                        }
                    }
                }
            };
            if let Err(e) = result {
                tracing::debug!(error = %e, "connection ended with an error");
            }
        });
    }
    drop(listener);
    let _ = stop.send(true);
    // Every connection holds one permit, so all of them back means all closed.
    let drained = connections.acquire_many(MAX_CONNECTIONS as u32);
    let _ = tokio::time::timeout(DRAIN_TIMEOUT, drained).await;
}

#[cfg(test)]
mod tests {
    use tokio::{
        io::AsyncWriteExt,
        net::{TcpSocket, TcpStream},
    };

    use super::*;
    use crate::{
        app::Services,
        config::{Config, LlmProvider},
        db::Db,
        download::Downloader,
        extract::build_extractor,
    };

    #[test]
    fn compares_secrets_exactly() {
        assert!(secrets_match("abc", "abc"));
        assert!(!secrets_match("abc", "abd"));
        assert!(!secrets_match("", "abc"));
        assert!(!secrets_match("abcd", "abc"));
    }

    async fn listen(limits: ConnectionLimits) -> (std::net::SocketAddr, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().display().to_string();
        let config = Config::from_lookup(|k| (k == "DATA_DIR").then(|| data.clone())).unwrap();
        let services = Services {
            messenger: None,
            zernio: None,
            fetcher: Arc::new(Downloader::new(&config.media_hosts, 1024).unwrap()),
            opener: None,
            routes: crate::routes::build_routes(&config).unwrap(),
            fallback: build_extractor(&LlmProvider::Heuristic, &config).unwrap(),
        };
        let app = App::new(config, Db::open_in_memory().unwrap(), services);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(serve_within(app, listener, std::future::pending(), limits));
        (address, dir)
    }

    const HEALTH: &[u8] = b"GET /health HTTP/1.1\r\nhost: x\r\n\r\n";

    #[tokio::test(flavor = "multi_thread")]
    async fn a_client_that_never_reads_is_dropped() {
        let (address, _dir) = listen(ConnectionLimits {
            write_stall: Duration::from_millis(300),
            lifetime: Duration::from_secs(600),
            grace: Duration::from_millis(200),
        })
        .await;
        let socket = TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(4096).unwrap();
        let (read, mut write) = socket.connect(address).await.unwrap().into_split();
        let requests = HEALTH.repeat(1000);
        let closed = tokio::time::timeout(Duration::from_secs(20), async {
            while write.write_all(&requests).await.is_ok() {}
        })
        .await;
        assert!(closed.is_ok(), "still connected");
        drop(read);
    }

    #[tokio::test]
    async fn no_connection_outlives_its_limit() {
        let (address, _dir) = listen(ConnectionLimits {
            write_stall: Duration::from_secs(600),
            lifetime: Duration::from_millis(400),
            grace: Duration::from_millis(200),
        })
        .await;
        let mut socket = TcpStream::connect(address).await.unwrap();
        socket.write_all(HEALTH).await.unwrap();
        let mut answer = Vec::new();
        let closed = tokio::time::timeout(Duration::from_secs(10), socket.read_to_end(&mut answer));
        assert!(closed.await.is_ok(), "still connected");
        assert!(answer.starts_with(b"HTTP/1.1 200"));
    }
}
