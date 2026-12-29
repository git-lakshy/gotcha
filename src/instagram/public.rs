//! Finds the video and the caption behind a pasted Instagram link.
//!
//! yt-dlp only looks the page up. The video itself is then fetched like any
//! other media, by `download`, with its host list, address check and size cap.
//! No account is used, so only public reels open.

use std::{ffi::OsString, time::Duration};

use anyhow::anyhow;
use async_trait::async_trait;

use crate::{error::StageError, saving::media};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Opened {
    /// The first video, or the first picture of a post without one.
    pub media_url: Option<String>,
    /// The other pictures of a post with several, in order.
    pub others: Vec<String>,
    pub caption: String,
}

#[async_trait]
pub trait LinkOpener: Send + Sync {
    /// `link` has the form `links::instagram_link` returns.
    async fn open(&self, link: &str) -> Result<Opened, StageError>;
    /// Where the cover of a post can be fetched just now; it moves after some days.
    async fn cover(&self, link: &str) -> Option<String>;
}

const TIMEOUT: Duration = Duration::from_secs(60);
/// Somebody is waiting for the reply it goes into.
const COVER_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OUTPUT: usize = 256 * 1024;

/// Instagram as anybody sees it without an account.
pub struct PublicPages {
    http: reqwest::Client,
    base: String,
}

impl PublicPages {
    pub fn new() -> anyhow::Result<Self> {
        Self::at("https://www.instagram.com")
    }

    fn at(base: &str) -> anyhow::Result<Self> {
        Ok(Self {
            // The address wanted is the one Instagram redirects to.
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(COVER_TIMEOUT)
                .user_agent("reel-watcher")
                .build()?,
            base: base.into(),
        })
    }
}

#[derive(serde::Deserialize)]
struct Page {
    url: Option<String>,
    description: Option<String>,
    thumbnail: Option<String>,
}

fn args(link: &str) -> Vec<OsString> {
    [
        "--ignore-config",
        "--no-cache-dir",
        "--no-playlist",
        "--no-warnings",
        "--use-extractors",
        "instagram",
        "--socket-timeout",
        "15",
        // Everything in a post with several pictures or videos: 20 is Instagram's limit.
        "--playlist-items",
        "1:20",
        // A photo post still has a caption and a picture.
        "--ignore-no-formats-error",
        "--format",
        "b[ext=mp4]/b",
        "--print",
        "%(.{url,description,thumbnail})j",
        "--",
        link,
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
}

fn parse(out: &[u8]) -> Result<Opened, StageError> {
    let filled = |s: Option<String>| s.filter(|s| !s.trim().is_empty());
    let pages: Vec<Page> = out
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect();
    if pages.is_empty() {
        return Err(StageError::Transient(anyhow!(
            "the link opener gave no usable answer"
        )));
    }
    let mut opened = Opened::default();
    let has_video = |page: &Page| page.url.as_ref().is_some_and(|u| !u.trim().is_empty());
    let main = pages.iter().position(has_video).unwrap_or(0);
    for (index, page) in pages.into_iter().enumerate() {
        if opened.caption.is_empty() {
            opened.caption = filled(page.description).unwrap_or_default();
        }
        if index == main {
            opened.media_url = filled(page.url).or(filled(page.thumbnail));
        } else {
            opened.others.extend(filled(page.thumbnail));
        }
    }
    if opened == Opened::default() {
        return Err(StageError::Permanent(anyhow!("the post is empty")));
    }
    Ok(opened)
}

/// What yt-dlp says when the post is private, deleted or never existed. Being
/// asked to slow down looks similar and is worth another try.
fn is_gone(message: &str) -> bool {
    let message = message.to_lowercase();
    let busy = ["rate-limit", "rate limit", "429", "timed out"];
    let gone = [
        "empty media response",
        "not available",
        "private",
        "no video in this post",
        "404",
        "unsupported url",
    ];
    !busy.iter().any(|s| message.contains(s)) && gone.iter().any(|s| message.contains(s))
}

#[async_trait]
impl LinkOpener for PublicPages {
    async fn open(&self, link: &str) -> Result<Opened, StageError> {
        match media::run("yt-dlp", args(link), MAX_OUTPUT, TIMEOUT).await {
            Ok(out) => parse(&out),
            Err(e) if is_gone(&e.to_string()) => Err(StageError::Permanent(anyhow!(
                "the post is private, deleted or needs a login"
            ))),
            Err(e) => Err(StageError::Transient(anyhow!(
                "could not open the link: {e}"
            ))),
        }
    }

    async fn cover(&self, link: &str) -> Option<String> {
        // A share link has a code of its own, which has no cover.
        let code = link.trim_end_matches('/').rsplit('/').next()?;
        if link.contains("/share/") {
            return None;
        }
        let page = format!("{}/p/{code}/media/?size=l", self.base);
        let answer = self.http.get(page).send().await.ok()?;
        let place = answer.headers().get(reqwest::header::LOCATION)?;
        place.to_str().ok().map(str::to_string)
    }
}

/// Whether yt-dlp can be run here.
pub async fn available() -> bool {
    let version = media::run(
        "yt-dlp",
        vec!["--ignore-config".into(), "--version".into()],
        4096,
        Duration::from_secs(20),
    );
    version.await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_reel_a_photo_and_nothing() {
        let reel = parse(b"{\"url\":\"https://x.fbcdn.net/v.mp4\",\"description\":\"Momos\",\"thumbnail\":\"https://x.fbcdn.net/t.jpg\"}\n").unwrap();
        assert_eq!(reel.media_url.as_deref(), Some("https://x.fbcdn.net/v.mp4"));
        assert_eq!(reel.caption, "Momos");
        let photo =
            parse(b"{\"thumbnail\":\"https://x.fbcdn.net/t.jpg\",\"description\":null}\n{}\n")
                .unwrap();
        assert_eq!(
            photo.media_url.as_deref(),
            Some("https://x.fbcdn.net/t.jpg")
        );
        let post = parse(
            b"{\"thumbnail\":\"https://x/1\",\"description\":\"Three spots\"}\n{\"url\":\"https://x/v\",\"thumbnail\":\"https://x/2\"}\n{\"thumbnail\":\"https://x/3\"}\n",
        )
        .unwrap();
        assert_eq!(post.media_url.as_deref(), Some("https://x/v"));
        assert_eq!(post.others, ["https://x/1", "https://x/3"]);
        assert_eq!(post.caption, "Three spots");
        assert!(!parse(b"{}").unwrap_err().is_transient());
        assert!(parse(b"").unwrap_err().is_transient());
    }

    #[test]
    fn tells_gone_from_busy() {
        assert!(is_gone(
            "ERROR: [Instagram] A: Instagram sent an empty media response."
        ));
        assert!(!is_gone(
            "Requested content is not available, rate-limit reached or login required"
        ));
        assert!(!is_gone("Unable to download webpage: timed out"));
        assert!(!is_gone("cannot run yt-dlp"));
    }

    #[test]
    fn the_link_can_only_be_a_link() {
        let args = args("--exec=evil");
        let at = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args.len(), at + 2);
    }

    #[tokio::test]
    async fn a_cover_is_where_instagram_points() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{path, query_param},
        };
        let server = MockServer::start().await;
        Mock::given(path("/p/Ab_1-/media/"))
            .and(query_param("size", "l"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("location", "https://x.fbcdn.net/a.jpg"),
            )
            .mount(&server)
            .await;
        let pages = PublicPages::at(&server.uri()).unwrap();
        let cover = pages.cover("https://www.instagram.com/reel/Ab_1-/").await;
        assert_eq!(cover.as_deref(), Some("https://x.fbcdn.net/a.jpg"));
        for none in [
            "https://www.instagram.com/reel/gone/",
            "https://www.instagram.com/share/reel/Ab_1-/",
        ] {
            assert_eq!(pages.cover(none).await, None, "{none}");
        }
    }
}
