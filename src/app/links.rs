//! Which links are what. Parsing only: nothing here touches the network.

use url::Url;

const MAX_URL_BYTES: usize = 8192;

fn web_url(s: &str) -> Option<Url> {
    if s.len() > MAX_URL_BYTES {
        return None;
    }
    let url = Url::parse(s).ok()?;
    let plain = matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none();
    plain.then_some(url)
}

fn is_instagram_host(host: &str) -> bool {
    matches!(host, "instagram.com" | "www.instagram.com")
}

/// The URL if it is an http(s) link worth storing, re-encoded so it holds no
/// spaces or control characters.
pub fn normalize(s: &str) -> Option<String> {
    let url = Url::parse(s.trim()).ok()?;
    let ok = matches!(url.scheme(), "http" | "https") && url.as_str().len() <= MAX_URL_BYTES;
    ok.then(|| url.to_string())
}

/// The canonical form of a link to an Instagram reel or post, if `token` is one.
pub fn instagram_link(token: &str) -> Option<String> {
    let token = token.trim_matches(|c: char| "<>()[]{}\"'“”‘’.,;:!".contains(c));
    let lower = token.get(..token.len().min(20))?.to_ascii_lowercase();
    let url = if lower.starts_with("instagram.com/") || lower.starts_with("www.instagram.com/") {
        web_url(&format!("https://{token}"))?
    } else {
        web_url(token)?
    };
    if !is_instagram_host(url.host_str()?) {
        return None;
    }
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    let is_kind = |k: &str| matches!(k, "reel" | "reels" | "p" | "tv");
    let (prefix, kind, code) = match parts.as_slice() {
        // Share links use a different code, so they must keep their own form.
        ["share", kind, code, ..] if is_kind(kind) => ("share/", *kind, *code),
        [kind, code, ..] if is_kind(kind) => ("", *kind, *code),
        [_user, kind, code, ..] if is_kind(kind) => ("", *kind, *code),
        _ => return None,
    };
    let valid = (1..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let kind = if kind == "reels" { "reel" } else { kind };
    valid.then(|| format!("https://www.instagram.com/{prefix}{kind}/{code}/"))
}

/// Splits a message into its distinct reel links and the words around them.
/// The words keep their lines: a 📍 line names a place up to its end.
pub fn split_links(text: &str) -> (Vec<String>, String) {
    let mut links: Vec<String> = Vec::new();
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut words = Vec::new();
        for token in line.split_whitespace() {
            match instagram_link(token) {
                Some(link) if !links.contains(&link) => links.push(link),
                Some(_) => {}
                None => words.push(token),
            }
        }
        if !words.is_empty() {
            lines.push(words.join(" "));
        }
    }
    (links, lines.join("\n"))
}

/// A link that still works later and can be sent back. Media CDN links expire.
pub fn lasting(s: &str) -> Option<String> {
    let url = web_url(s)?;
    let host = url.host_str()?;
    let lasting =
        is_instagram_host(host) || matches!(host, "facebook.com" | "www.facebook.com" | "fb.watch");
    lasting.then(|| url.to_string())
}

/// Whether the worker may download this: https, on a media host, and never a
/// page on instagram.com.
pub fn is_fetchable(s: &str, media_hosts: &[String]) -> bool {
    let Some(url) = web_url(s) else { return false };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.');
    url.scheme() == "https"
        && !is_instagram_host(host)
        && media_hosts.iter().any(|suffix| {
            host == suffix
                || host
                    .strip_suffix(suffix.as_str())
                    .is_some_and(|h| h.ends_with('.'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalises_reel_links() {
        let want = Some("https://www.instagram.com/reel/AbC_-1/".to_string());
        for ok in [
            "https://www.instagram.com/reel/AbC_-1/?igsh=xyz#f",
            "http://instagram.com/reels/AbC_-1",
            "instagram.com/reel/AbC_-1/",
            "WWW.Instagram.com/reel/AbC_-1/",
            "(https://www.instagram.com/someone/reel/AbC_-1/),",
        ] {
            assert_eq!(instagram_link(ok), want, "{ok}");
        }
        assert_eq!(
            instagram_link("https://instagram.com/p/x1/").as_deref(),
            Some("https://www.instagram.com/p/x1/")
        );
        assert_eq!(
            instagram_link("https://www.instagram.com/share/reel/BAx/").as_deref(),
            Some("https://www.instagram.com/share/reel/BAx/")
        );
    }

    #[test]
    fn rejects_look_alikes() {
        for bad in [
            "https://instagram.com.evil.example/reel/abc/",
            "https://evilinstagram.com/reel/abc/",
            "https://evil.example/instagram.com/reel/abc/",
            "https://user@instagram.com/reel/abc/",
            "https://instagram.com@evil.example/reel/abc/",
            "https://instagram.com:444/reel/abc/",
            "https://instagram.com./reel/abc/",
            "ftp://instagram.com/reel/abc/",
            "https://www.instagram.com/someuser/",
            "https://www.instagram.com/reel/",
            "https://www.instagram.com/reel/a%2Fb/",
            "reel/abc",
            "चाउमीन",
            "🍜🍜🍜🍜🍜🍜🍜🍜",
        ] {
            assert_eq!(instagram_link(bad), None, "{bad}");
        }
    }

    #[test]
    fn keeps_the_words_around_links() {
        let (links, note) = split_links(
            "best momos https://www.instagram.com/reel/a/?x=1 in delhi instagram.com/reel/a https://instagram.com/p/b",
        );
        assert_eq!(links.len(), 2);
        assert_eq!(note, "best momos in delhi");
    }

    #[test]
    fn only_web_links_are_lasting() {
        assert!(lasting("https://www.instagram.com/reel/a/").is_some());
        assert!(lasting("https://lookaside.fbsbx.com/ig_messaging_cdn/?asset_id=1").is_none());
        assert!(lasting("https://scontent.cdninstagram.com/v.mp4").is_none());
        assert!(lasting("javascript:alert(1)").is_none());
    }

    #[test]
    fn fetches_only_from_media_hosts() {
        let hosts = ["fbsbx.com".to_string(), "instagram.com".to_string()];
        assert!(is_fetchable("https://lookaside.fbsbx.com/x?sig=1", &hosts));
        assert!(!is_fetchable("http://lookaside.fbsbx.com/x", &hosts));
        assert!(!is_fetchable("https://evilfbsbx.com/x", &hosts));
        assert!(!is_fetchable("https://fbsbx.com.evil.example/x", &hosts));
        assert!(!is_fetchable("https://www.instagram.com/reel/a/", &hosts));
        assert!(!is_fetchable("file:///etc/passwd", &hosts));
    }

    #[test]
    fn normalize_encodes_odd_characters() {
        let url = normalize("https://a.example/x y\n.mp4").unwrap();
        assert!(!url.contains([' ', '\n']), "{url}");
        assert_eq!(normalize("data:text/plain,hi"), None);
    }
}
