//! Safe media download. Owned by the Instagram builder.
//!
//! The URL is untrusted, so the main threat is SSRF: a link that makes this
//! machine talk to itself or its LAN. Three layers stop that. The URL must be
//! https on an allowlisted domain name, every redirect is checked again the same
//! way, and the DNS resolver used for the actual connection drops non-public
//! addresses (so a name cannot be re-pointed between a check and the connect).
//!
//! No error from here contains a URL: CDN links carry signatures in the query.

use std::{
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::Path,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use anyhow::{anyhow, bail};
use async_trait::async_trait;
use reqwest::{
    Response, StatusCode,
    dns::{Name, Resolve, Resolving},
    header,
};
use tokio::io::AsyncWriteExt;
use url::Url;

use crate::error::StageError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    Video,
    Image,
}

#[derive(Debug, Clone, Copy)]
pub struct Downloaded {
    pub media_type: MediaType,
    pub bytes: u64,
}

#[async_trait]
pub trait Fetcher: Send + Sync {
    /// Writes the media at `url` to `dest`. Leaves no file behind on failure.
    /// Anything that is not a video or image (for example an HTML page) is `Permanent`.
    async fn fetch(&self, url: &str, dest: &Path) -> Result<Downloaded, StageError>;
}

const MAX_URL_BYTES: usize = 8 * 1024;
const MAX_REDIRECTS: usize = 5;
/// Enough leading bytes to recognise every accepted format.
const SNIFF_BYTES: usize = 12;

#[derive(Debug, Clone, Copy)]
struct Timeouts {
    connect: Duration,
    /// Longest silence between two reads.
    idle: Duration,
    total: Duration,
}

const TIMEOUTS: Timeouts = Timeouts {
    connect: Duration::from_secs(10),
    idle: Duration::from_secs(30),
    total: Duration::from_secs(600),
};

/// Lets unit tests reach a mock server on loopback over plain http. The field
/// only exists under `cfg(test)`, so no release build and no setting can turn
/// it on.
#[derive(Debug, Clone, Copy, Default)]
struct Relaxed {
    #[cfg(test)]
    loopback_http: bool,
}

impl Relaxed {
    fn loopback_http(self) -> bool {
        #[cfg(test)]
        {
            self.loopback_http
        }
        #[cfg(not(test))]
        {
            false
        }
    }
}

type LookupFuture = Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send>>;
type Lookup = Arc<dyn Fn(String) -> LookupFuture + Send + Sync>;

fn system_lookup() -> Lookup {
    Arc::new(|host: String| -> LookupFuture {
        Box::pin(async move {
            let addrs = tokio::net::lookup_host((host.as_str(), 0u16)).await?;
            Ok(addrs.map(|a| a.ip()).collect())
        })
    })
}

#[derive(Debug, thiserror::Error)]
#[error("host resolves only to non-public addresses")]
struct BlockedAddress;

struct GuardedResolver {
    lookup: Lookup,
    relaxed: Relaxed,
}

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let pending = (self.lookup)(name.as_str().to_owned());
        let relaxed = self.relaxed;
        Box::pin(async move {
            let found = pending.await?;
            if found.is_empty() {
                return Err(io::Error::new(io::ErrorKind::NotFound, "no addresses").into());
            }
            let usable: Vec<SocketAddr> = found
                .into_iter()
                .filter(|ip| is_public(*ip) || (relaxed.loopback_http() && ip.is_loopback()))
                // Port 0 means "take the port from the URL".
                .map(|ip| SocketAddr::new(ip, 0))
                .collect();
            if usable.is_empty() {
                return Err(BlockedAddress.into());
            }
            let addrs: reqwest::dns::Addrs = Box::new(usable.into_iter());
            Ok(addrs)
        })
    }
}

/// True only for addresses that are reachable across the public internet.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !matches!(
        (a, b, c),
        (0 | 10 | 127, _, _)
            | (100, 64..=127, _)
            | (169, 254, _)
            | (172, 16..=31, _)
            | (192, 0, 0 | 2)
            | (192, 88, 99)
            | (192, 168, _)
            | (198, 18..=19, _)
            | (198, 51, 100)
            | (203, 0, 113)
            | (224..=255, _, _)
    )
}

/// An allowlist rather than a blocklist: only global unicast (2000::/3), which
/// already excludes loopback, unique-local, link-local, multicast, IPv4-mapped
/// and the NAT64 prefixes.
fn is_public_v6(ip: Ipv6Addr) -> bool {
    let [a, b, ..] = ip.segments();
    let global_unicast = a & 0xe000 == 0x2000;
    let special = (a == 0x2001 && b < 0x0200) // protocol assignments, Teredo
        || (a == 0x2001 && b == 0x0db8) // documentation
        || a == 0x2002 // 6to4 embeds an IPv4 address
        || (a == 0x3fff && b < 0x1000); // documentation
    global_unicast && !special
}

fn normalize_suffix(raw: &str) -> anyhow::Result<String> {
    let suffix = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    let labels_ok = suffix.split('.').all(|label| {
        !label.is_empty()
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    let numeric_tld = suffix
        .rsplit('.')
        .next()
        .is_some_and(|tld| tld.bytes().all(|b| b.is_ascii_digit()));
    if !suffix.contains('.') || !labels_ok || numeric_tld {
        bail!("media host entries must be domain names such as cdninstagram.com");
    }
    Ok(suffix)
}

/// https only, allowlisted hosts (including redirects), public addresses only,
/// size cap and timeouts.
pub struct Downloader {
    client: reqwest::Client,
    suffixes: Vec<String>,
    max_bytes: u64,
    total_timeout: Duration,
    relaxed: Relaxed,
}

impl Downloader {
    pub fn new(allowed_host_suffixes: &[String], max_bytes: u64) -> anyhow::Result<Self> {
        Self::build(
            allowed_host_suffixes,
            max_bytes,
            system_lookup(),
            Relaxed::default(),
            TIMEOUTS,
        )
    }

    fn build(
        allowed_host_suffixes: &[String],
        max_bytes: u64,
        lookup: Lookup,
        relaxed: Relaxed,
        timeouts: Timeouts,
    ) -> anyhow::Result<Self> {
        if max_bytes == 0 {
            bail!("the media size limit must be positive");
        }
        let suffixes = allowed_host_suffixes
            .iter()
            .map(|s| normalize_suffix(s))
            .collect::<anyhow::Result<Vec<_>>>()?;
        if suffixes.is_empty() {
            bail!("at least one media host is required");
        }
        // Other dependencies switch on reqwest's decompression and system proxy
        // features, so both have to be turned off here. A proxy would resolve
        // names itself and skip the address check.
        let client = reqwest::Client::builder()
            .dns_resolver(GuardedResolver { lookup, relaxed })
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .https_only(!relaxed.loopback_http())
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_zstd()
            .no_deflate()
            .connect_timeout(timeouts.connect)
            .read_timeout(timeouts.idle)
            .user_agent(concat!("reel-bot/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            client,
            suffixes,
            max_bytes,
            total_timeout: timeouts.total,
            relaxed,
        })
    }

    /// Applied to the first URL and to every redirect target.
    fn check_url(&self, url: &Url) -> Result<(), StageError> {
        let relaxed = self.relaxed.loopback_http();
        if url.scheme() != "https" && !(relaxed && url.scheme() == "http") {
            return Err(refused("media URL must use https"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(refused("media URL must not carry credentials"));
        }
        if url.port().is_some() && !relaxed {
            return Err(refused("media URL must use the default port"));
        }
        let Some(url::Host::Domain(host)) = url.host() else {
            return Err(refused("media URL must name a host, not an address"));
        };
        let allowed = self.suffixes.iter().any(|suffix| {
            host == suffix
                || host
                    .strip_suffix(suffix.as_str())
                    .is_some_and(|sub| sub.len() > 1 && sub.ends_with('.'))
        });
        if !allowed {
            let host = crate::types::truncate(host, 253);
            return Err(StageError::permanent(anyhow!(
                "media host is not allowed: {host}"
            )));
        }
        Ok(())
    }

    /// Follows redirects by hand so that each hop passes `check_url`.
    async fn request(&self, raw: &str) -> Result<Response, StageError> {
        if raw.len() > MAX_URL_BYTES {
            return Err(refused("media URL is too long"));
        }
        let mut url = Url::parse(raw).map_err(|_| refused("media URL is not a valid URL"))?;
        for _ in 0..=MAX_REDIRECTS {
            self.check_url(&url)?;
            let response = self
                .client
                .get(url.clone())
                .header(header::ACCEPT_ENCODING, "identity")
                .send()
                .await
                .map_err(network_error)?;
            let status = response.status();
            if !matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
                return Ok(response);
            }
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| refused("redirect without a usable location"))?;
            if location.len() > MAX_URL_BYTES {
                return Err(refused("media URL is too long"));
            }
            url = url
                .join(location)
                .map_err(|_| refused("redirect to an invalid URL"))?;
        }
        Err(refused("too many redirects"))
    }

    async fn download(&self, url: &str, dest: &Path) -> Result<Downloaded, StageError> {
        let mut response = self.request(url).await?;

        let status = response.status();
        if status != StatusCode::OK {
            let error = anyhow!("media server answered {}", status.as_u16());
            let retry = status.is_server_error() || matches!(status.as_u16(), 408 | 425 | 429);
            return Err(if retry {
                StageError::Transient(error)
            } else {
                StageError::Permanent(error)
            });
        }
        let encoded = response
            .headers()
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"));
        if encoded {
            return Err(refused("media server sent a compressed body"));
        }
        let declared = declared_type(&response)?;
        if response
            .content_length()
            .is_some_and(|n| n > self.max_bytes)
        {
            return Err(refused("media is larger than the size limit"));
        }

        let dir = match dest.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        // Created with mode 0600. `TempPath` removes the file when dropped, which
        // covers every early return and a cancelled future.
        let (file, temp_path) = tempfile::Builder::new()
            .prefix(".download-")
            .suffix(".part")
            .tempfile_in(dir)
            .map_err(local_error)?
            .into_parts();
        let mut file = tokio::fs::File::from_std(file);

        let mut head = Vec::with_capacity(SNIFF_BYTES);
        let mut media_type = None;
        let mut bytes: u64 = 0;
        while let Some(chunk) = response.chunk().await.map_err(network_error)? {
            // Content-Length is only a hint; count what actually arrives.
            bytes = bytes.saturating_add(chunk.len() as u64);
            if bytes > self.max_bytes {
                return Err(refused("media is larger than the size limit"));
            }
            if media_type.is_none() {
                let missing = SNIFF_BYTES.saturating_sub(head.len());
                head.extend(chunk.iter().take(missing));
                if head.len() >= SNIFF_BYTES {
                    media_type = Some(classify(&head, declared)?);
                }
            }
            file.write_all(&chunk).await.map_err(local_error)?;
        }
        let media_type = match media_type {
            Some(t) => t,
            None => classify(&head, declared)?,
        };
        // tokio reports write errors late; flush before trusting the file.
        file.flush().await.map_err(local_error)?;
        file.sync_all().await.map_err(local_error)?;
        drop(file);
        temp_path.persist(dest).map_err(|e| local_error(e.error))?;
        Ok(Downloaded { media_type, bytes })
    }
}

#[async_trait]
impl Fetcher for Downloader {
    async fn fetch(&self, url: &str, dest: &Path) -> Result<Downloaded, StageError> {
        tokio::time::timeout(self.total_timeout, self.download(url, dest))
            .await
            .unwrap_or_else(|_| Err(StageError::transient(anyhow!("media download timed out"))))
    }
}

/// A rejection that retrying cannot change.
fn refused(reason: &'static str) -> StageError {
    StageError::permanent(anyhow!(reason))
}

fn local_error(e: io::Error) -> StageError {
    StageError::transient(anyhow!(e).context("could not store the media file"))
}

fn network_error(e: reqwest::Error) -> StageError {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(&e);
    while let Some(current) = source {
        if current.is::<BlockedAddress>() {
            return refused("media host resolves to a non-public address");
        }
        source = current.source();
    }
    let builder = e.is_builder();
    let error = anyhow!(e.without_url()).context("media request failed");
    if builder {
        StageError::Permanent(error)
    } else {
        StageError::Transient(error)
    }
}

/// What the `Content-Type` header claims. `None` means it says nothing useful.
fn declared_type(response: &Response) -> Result<Option<MediaType>, StageError> {
    let Some(value) = response.headers().get(header::CONTENT_TYPE) else {
        return Ok(None);
    };
    let value = value.to_str().unwrap_or("invalid").to_ascii_lowercase();
    let mime = value.split(';').next().unwrap_or_default().trim();
    if mime.starts_with("video/") {
        Ok(Some(MediaType::Video))
    } else if mime.starts_with("image/") && mime != "image/svg+xml" {
        Ok(Some(MediaType::Image))
    } else if matches!(
        mime,
        "application/octet-stream" | "binary/octet-stream" | ""
    ) {
        Ok(None)
    } else {
        Err(refused("media server did not send a video or image"))
    }
}

/// The file's own leading bytes decide the type; the header must not disagree.
fn classify(head: &[u8], declared: Option<MediaType>) -> Result<MediaType, StageError> {
    let sniffed = sniff(head).ok_or_else(|| refused("file is not a known video or image"))?;
    if declared.is_some_and(|d| d != sniffed) {
        return Err(refused("file contents do not match the content type"));
    }
    Ok(sniffed)
}

fn sniff(head: &[u8]) -> Option<MediaType> {
    match head {
        [0xff, 0xd8, 0xff, ..]
        | [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..]
        | [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..]
        | [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some(MediaType::Image),
        // Matroska and WebM.
        [0x1a, 0x45, 0xdf, 0xa3, ..] => Some(MediaType::Video),
        // MP4 and QuickTime family; the brand tells pictures and audio apart.
        [_, _, _, _, b'f', b't', b'y', b'p', a, b, c, d, ..] => match &[*a, *b, *c, *d] {
            b"heic" | b"heix" | b"mif1" | b"msf1" | b"avif" | b"avis" => Some(MediaType::Image),
            b"M4A " | b"M4B " | b"M4P " => None,
            _ => Some(MediaType::Video),
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::fs::PermissionsExt,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use tokio::io::AsyncReadExt;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };

    use super::*;

    const MP4: &[u8] = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2 video data";
    const JPEG: &[u8] = b"\xff\xd8\xff\xe0\x00\x10JFIF\x00 image data";

    fn hosts() -> Vec<String> {
        ["fbsbx.com", "cdn.test"].map(String::from).to_vec()
    }

    fn lookup_to(ips: &[&str]) -> Lookup {
        let ips: Vec<IpAddr> = ips.iter().map(|s| s.parse().unwrap()).collect();
        Arc::new(move |_| -> LookupFuture {
            let ips = ips.clone();
            Box::pin(async move { Ok(ips) })
        })
    }

    const QUICK: Timeouts = Timeouts {
        connect: Duration::from_secs(5),
        idle: Duration::from_secs(5),
        total: Duration::from_secs(20),
    };

    fn relaxed_with(max: u64, timeouts: Timeouts) -> Downloader {
        let relaxed = Relaxed {
            loopback_http: true,
        };
        Downloader::build(&hosts(), max, lookup_to(&["127.0.0.1"]), relaxed, timeouts).unwrap()
    }

    fn relaxed() -> Downloader {
        relaxed_with(1024, QUICK)
    }

    fn on(server: &MockServer, route: &str) -> String {
        format!("http://media.cdn.test:{}{route}", server.address().port())
    }

    async fn serve(route: &str, response: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(response)
            .mount(&server)
            .await;
        server
    }

    fn entries(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    async fn expect_failure(response: ResponseTemplate, transient: bool) -> String {
        let server = serve("/m", response).await;
        let dir = tempfile::tempdir().unwrap();
        let error = relaxed()
            .fetch(&on(&server, "/m?sig=TOPSECRET"), &dir.path().join("out"))
            .await
            .unwrap_err();
        assert_eq!(error.is_transient(), transient, "{error}");
        assert!(entries(dir.path()).is_empty(), "{:?}", entries(dir.path()));
        let text = format!("{error} {error:?}");
        assert!(!text.contains("TOPSECRET"), "{text}");
        text
    }

    fn body(bytes: &[u8], content_type: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_raw(bytes.to_vec(), content_type)
    }

    /// Serves one hand-written response, then holds the socket open or closes it.
    async fn raw_server(response: Vec<u8>, hold_open: bool) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            let _ = socket.read(&mut request).await;
            let _ = socket.write_all(&response).await;
            let _ = socket.flush().await;
            if hold_open {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
        format!("http://media.cdn.test:{port}/v")
    }

    fn partial_response() -> Vec<u8> {
        let mut r =
            b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 500\r\n\r\n".to_vec();
        r.extend_from_slice(MP4);
        r
    }

    #[tokio::test]
    async fn downloads_video_and_image_privately() {
        for (bytes, content_type, expected) in [
            (MP4, "video/mp4", MediaType::Video),
            (JPEG, "image/jpeg; charset=binary", MediaType::Image),
            (MP4, "application/octet-stream", MediaType::Video),
        ] {
            let server = serve("/m", body(bytes, content_type)).await;
            let dir = tempfile::tempdir().unwrap();
            let dest = dir.path().join("out.bin");
            let got = relaxed().fetch(&on(&server, "/m"), &dest).await.unwrap();
            assert_eq!(got.media_type, expected);
            assert_eq!(got.bytes, bytes.len() as u64);
            assert_eq!(std::fs::read(&dest).unwrap(), bytes);
            let mode = std::fs::metadata(&dest).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            assert_eq!(entries(dir.path()), ["out.bin"]);
        }
    }

    #[tokio::test]
    async fn refuses_html_and_disguises() {
        let html = b"<!DOCTYPE html><html><body>log in</body></html>";
        expect_failure(body(html, "text/html"), false).await;
        expect_failure(body(html, "video/mp4"), false).await;
        expect_failure(body(html, "application/octet-stream"), false).await;
        expect_failure(body(MP4, "text/html"), false).await;
        expect_failure(body(MP4, "image/jpeg"), false).await;
        expect_failure(body(JPEG, "video/mp4"), false).await;
        expect_failure(body(b"<svg xmlns='x'></svg>", "image/svg+xml"), false).await;
        expect_failure(body(b"", "video/mp4"), false).await;
        expect_failure(
            body(b"\xff\xd8", "image/jpeg").insert_header("x", "y"),
            false,
        )
        .await;
    }

    #[tokio::test]
    async fn refuses_compressed_bodies() {
        let response = body(MP4, "video/mp4").insert_header("content-encoding", "gzip");
        expect_failure(response, false).await;
    }

    #[tokio::test]
    async fn classifies_http_statuses() {
        for status in [400, 401, 403, 404, 410, 206, 204, 304] {
            expect_failure(ResponseTemplate::new(status), false).await;
        }
        for status in [408, 429, 500, 502, 503] {
            expect_failure(ResponseTemplate::new(status), true).await;
        }
    }

    #[tokio::test]
    async fn refuses_declared_oversize() {
        let mut big = MP4.to_vec();
        big.resize(2000, 0);
        let text = expect_failure(body(&big, "video/mp4"), false).await;
        assert!(text.contains("size limit"), "{text}");
    }

    #[tokio::test]
    async fn enforces_the_cap_while_streaming() {
        // Chunked, so there is no Content-Length to check up front.
        let mut response =
            b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nTransfer-Encoding: chunked\r\n\r\n"
                .to_vec();
        for i in 0..20 {
            let mut chunk = if i == 0 { MP4.to_vec() } else { Vec::new() };
            chunk.resize(200, 0);
            response.extend_from_slice(b"c8\r\n");
            response.extend_from_slice(&chunk);
            response.extend_from_slice(b"\r\n");
        }
        response.extend_from_slice(b"0\r\n\r\n");
        let url = raw_server(response, true).await;
        let dir = tempfile::tempdir().unwrap();
        let error = relaxed()
            .fetch(&url, &dir.path().join("out"))
            .await
            .unwrap_err();
        assert!(!error.is_transient());
        assert!(error.to_string().contains("size limit"), "{error}");
        assert!(entries(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn a_type_split_across_chunks_is_still_recognised() {
        let mut response =
            b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nTransfer-Encoding: chunked\r\n\r\n"
                .to_vec();
        for byte in MP4 {
            response.extend_from_slice(b"1\r\n");
            response.push(*byte);
            response.extend_from_slice(b"\r\n");
        }
        response.extend_from_slice(b"0\r\n\r\n");
        let url = raw_server(response, true).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out");
        let got = relaxed().fetch(&url, &dest).await.unwrap();
        assert_eq!(got.media_type, MediaType::Video);
        assert_eq!(std::fs::read(dest).unwrap(), MP4);
    }

    #[tokio::test]
    async fn truncated_body_is_transient_and_keeps_the_old_file() {
        let url = raw_server(partial_response(), false).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out");
        std::fs::write(&dest, b"previous").unwrap();
        let error = relaxed().fetch(&url, &dest).await.unwrap_err();
        assert!(error.is_transient(), "{error}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous");
        assert_eq!(entries(dir.path()), ["out"]);
    }

    #[tokio::test]
    async fn stalled_bodies_hit_the_idle_and_total_timeouts() {
        let short = Duration::from_millis(300);
        for timeouts in [
            Timeouts {
                idle: short,
                ..QUICK
            },
            Timeouts {
                total: short,
                ..QUICK
            },
        ] {
            let url = raw_server(partial_response(), true).await;
            let dir = tempfile::tempdir().unwrap();
            let error = relaxed_with(1024, timeouts)
                .fetch(&url, &dir.path().join("out"))
                .await
                .unwrap_err();
            assert!(error.is_transient(), "{error}");
            assert!(entries(dir.path()).is_empty());
        }
    }

    #[tokio::test]
    async fn cancellation_leaves_nothing_behind() {
        let url = raw_server(partial_response(), true).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out");
        let task = tokio::spawn(async move { relaxed().fetch(&url, &dest).await.map(|_| ()) });
        for _ in 0..500 {
            if !entries(dir.path()).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            entries(dir.path()).len(),
            1,
            "temp file should exist mid-download"
        );
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(entries(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn refused_connection_is_transient() {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let dir = tempfile::tempdir().unwrap();
        let error = relaxed()
            .fetch(
                &format!("http://media.cdn.test:{port}/v?sig=TOPSECRET"),
                &dir.path().join("out"),
            )
            .await
            .unwrap_err();
        assert!(error.is_transient());
        assert!(!format!("{error} {error:?}").contains("TOPSECRET"));
    }

    #[tokio::test]
    async fn follows_allowed_redirects() {
        let server = serve("/final", body(MP4, "video/mp4")).await;
        Mock::given(path("/relative"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/absolute"))
            .mount(&server)
            .await;
        Mock::given(path("/absolute"))
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("location", on(&server, "/final").as_str()),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let got = relaxed()
            .fetch(&on(&server, "/relative"), &dir.path().join("out"))
            .await
            .unwrap();
        assert_eq!(got.media_type, MediaType::Video);
    }

    #[tokio::test]
    async fn checks_every_redirect_target() {
        let target = serve("/secret", body(MP4, "video/mp4")).await;
        let port = target.address().port();
        for location in [
            format!("http://127.0.0.1:{port}/secret"),
            format!("http://[::1]:{port}/secret"),
            format!("http://localhost:{port}/secret"),
            format!("http://evil-cdn.test.example:{port}/secret"),
            format!("http://user@media.cdn.test:{port}/secret"),
            "file:///etc/passwd".to_string(),
            "//169.254.169.254/latest/meta-data".to_string(),
        ] {
            let response = ResponseTemplate::new(302).insert_header("location", location.as_str());
            expect_failure(response, false).await;
        }
        assert!(target.received_requests().await.unwrap().is_empty());
        expect_failure(ResponseTemplate::new(302), false).await;
    }

    #[tokio::test]
    async fn bounds_redirect_chains() {
        let server = serve(
            "/loop",
            ResponseTemplate::new(302).insert_header("location", "/loop"),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let error = relaxed()
            .fetch(&on(&server, "/loop"), &dir.path().join("out"))
            .await
            .unwrap_err();
        assert!(!error.is_transient());
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            MAX_REDIRECTS + 1
        );
    }

    #[tokio::test]
    async fn refuses_hostile_urls_before_resolving() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let lookup: Lookup = Arc::new(move |_| -> LookupFuture {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(Vec::new()) })
        });
        let downloader =
            Downloader::build(&hosts(), 1024, lookup, Relaxed::default(), QUICK).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let long = format!("https://fbsbx.com/{}", "a".repeat(MAX_URL_BYTES));
        for url in [
            "",
            "not a url",
            long.as_str(),
            "http://lookaside.fbsbx.com/v",
            "ftp://lookaside.fbsbx.com/v",
            "file:///etc/passwd",
            "data:video/mp4;base64,AAAA",
            "https://evil-fbsbx.com/v",
            "https://fbsbx.com.evil.example/v",
            "https://fbsbx.com@evil.example/v",
            "https://evil.example\\@fbsbx.com/v",
            "https://user:pw@lookaside.fbsbx.com/v",
            "https://user@fbsbx.com/v",
            "https://lookaside.fbsbx.com./v",
            "https://.fbsbx.com/v",
            "https://lookaside.fbsbx.com:8443/v",
            "https://lookaside.fbsbx.com:80/v",
            "https://127.0.0.1/v",
            "https://2130706433/v",
            "https://0x7f.1/v",
            "https://[::1]/v",
            "https://[::ffff:127.0.0.1]/v",
            "https://localhost/v",
            "https://example.com/?u=fbsbx.com",
            "https://example.com/#.fbsbx.com",
        ] {
            let error = downloader
                .fetch(url, &dir.path().join("out"))
                .await
                .unwrap_err();
            assert!(!error.is_transient(), "{url}: {error}");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(entries(dir.path()).is_empty());
    }

    #[test]
    fn accepts_allowed_hosts() {
        let downloader = Downloader::new(&hosts(), 1).unwrap();
        for url in [
            "https://fbsbx.com/v",
            "https://lookaside.fbsbx.com/ig_messaging_cdn/?asset_id=1&signature=x",
            "https://LOOKASIDE.FBSBX.COM:443/v",
            "https://a.b.cdn.test/v",
        ] {
            downloader.check_url(&Url::parse(url).unwrap()).unwrap();
        }
    }

    #[tokio::test]
    async fn never_connects_to_non_public_dns_answers() {
        for ip in [
            "127.0.0.1",
            "10.0.0.5",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
            "fe80::1",
            "fd00::1",
        ] {
            let downloader =
                Downloader::build(&hosts(), 1024, lookup_to(&[ip]), Relaxed::default(), QUICK)
                    .unwrap();
            let dir = tempfile::tempdir().unwrap();
            let error = downloader
                .fetch("https://rebind.fbsbx.com/v", &dir.path().join("out"))
                .await
                .unwrap_err();
            assert!(!error.is_transient(), "{ip}: {error}");
            assert!(error.to_string().contains("non-public"), "{ip}: {error}");
        }
    }

    #[tokio::test]
    async fn resolver_keeps_only_public_answers() {
        let resolver = GuardedResolver {
            lookup: lookup_to(&["127.0.0.1", "93.184.216.34", "::1", "2606:4700::1111"]),
            relaxed: Relaxed::default(),
        };
        let addrs: Vec<String> = resolver
            .resolve("x.fbsbx.com".parse().unwrap())
            .await
            .unwrap()
            .map(|a| a.to_string())
            .collect();
        assert_eq!(addrs, ["93.184.216.34:0", "[2606:4700::1111]:0"]);
    }

    #[tokio::test]
    async fn dns_failure_is_transient() {
        let lookup: Lookup = Arc::new(|_| -> LookupFuture {
            Box::pin(async { Err(io::Error::other("no such host")) })
        });
        let downloader =
            Downloader::build(&hosts(), 1024, lookup, Relaxed::default(), QUICK).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let error = downloader
            .fetch("https://x.fbsbx.com/v", &dir.path().join("out"))
            .await
            .unwrap_err();
        assert!(error.is_transient(), "{error}");
    }

    #[test]
    fn classifies_addresses() {
        for ip in [
            "0.0.0.0",
            "0.1.2.3",
            "10.255.255.255",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.170",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.0.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::127.0.0.1",
            "::ffff:127.0.0.1",
            "::ffff:8.8.8.8",
            "::ffff:0:127.0.0.1",
            "64:ff9b::a00:1",
            "64:ff9b:1::1",
            "100::1",
            "2001::1",
            "2001:db8::1",
            "2002:7f00:1::1",
            "3fff::1",
            "5f00::1",
            "fc00::1",
            "fdff::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip} must be blocked");
        }
        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "31.13.64.1",
            "100.63.255.255",
            "100.128.0.1",
            "157.240.1.1",
            "172.15.0.1",
            "172.32.0.1",
            "198.20.0.1",
            "223.255.255.255",
            "2001:4860:4860::8888",
            "2606:4700::1111",
            "2a03:2880::1",
        ] {
            assert!(is_public(ip.parse().unwrap()), "{ip} must be allowed");
        }
    }

    #[test]
    fn rejects_unusable_settings() {
        assert!(Downloader::new(&hosts(), 0).is_err());
        assert!(Downloader::new(&[], 1).is_err());
        for bad in [
            "com",
            "",
            "a..b",
            "fbsbx.com.",
            "127.0.0.1",
            "a.com/x",
            "*.a.com",
        ] {
            assert!(Downloader::new(&[bad.to_string()], 1).is_err(), "{bad}");
        }
        assert!(Downloader::new(&[".FBCDN.net".to_string()], 1).is_ok());
    }
}
