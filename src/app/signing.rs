//! Signed, expiring tokens: media links, so Instagram can fetch a video without
//! a login, and web links, so a person can open their library.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

/// Separates this key from every other use of the app secret.
const DOMAIN: &[u8] = b"reel-bot/media-url/v1";

/// How long a link handed to Instagram stays valid.
pub const URL_TTL_SECS: i64 = 15 * 60;

#[derive(Clone)]
pub struct MediaSigner {
    /// Keyed once, so that signing has no fallible step.
    mac: Option<Hmac<Sha256>>,
}

fn keyed(key: &[u8]) -> Option<Hmac<Sha256>> {
    Hmac::<Sha256>::new_from_slice(key).ok()
}

/// A key of its own for each use of the app secret.
fn derived(secret: &[u8], domain: &[u8]) -> Option<Hmac<Sha256>> {
    let mut mac = keyed(secret)?;
    mac.update(domain);
    keyed(&mac.finalize().into_bytes())
}

impl MediaSigner {
    pub fn new(app_secret: &[u8]) -> Self {
        // HMAC accepts any key length; if that ever changed, no link would verify.
        Self {
            mac: derived(app_secret, DOMAIN),
        }
    }

    fn mac(&self, id: i64, exp: i64) -> Option<Hmac<Sha256>> {
        let mut mac = self.mac.clone()?;
        mac.update(format!("{id}.{exp}").as_bytes());
        Some(mac)
    }

    /// `None` only if the signer could not be keyed.
    pub fn sign(&self, id: i64, exp: i64) -> Option<String> {
        Some(hex::encode(self.mac(id, exp)?.finalize().into_bytes()))
    }

    /// True for an unexpired signature over exactly this id and expiry.
    pub fn verify(&self, id: i64, exp: i64, signature: &str, now: i64) -> bool {
        let Ok(bytes) = hex::decode(signature) else {
            return false;
        };
        let genuine = self
            .mac(id, exp)
            .is_some_and(|mac| mac.verify_slice(&bytes).is_ok());
        genuine && now <= exp
    }

    pub fn url(&self, base: &str, id: i64, now: i64) -> Option<String> {
        let exp = now.saturating_add(URL_TTL_SECS);
        let sig = self.sign(id, exp)?;
        Some(format!("{base}/media/{id}?exp={exp}&sig={sig}"))
    }
}

/// How long a web link works.
pub const SESSION_TTL_SECS: i64 = 24 * 60 * 60;
const SESSION_DOMAIN: &[u8] = b"reel-bot/web-session/v1";
const MAX_TOKEN_BYTES: usize = 256;

/// Tokens that say "this person, until then". Nothing is stored: a token stops
/// working when it expires, when the person leaves the allowlist, or when the
/// app secret changes.
#[derive(Clone)]
pub struct SessionSigner {
    mac: Option<Hmac<Sha256>>,
}

impl SessionSigner {
    pub fn new(app_secret: &[u8]) -> Self {
        Self {
            mac: derived(app_secret, SESSION_DOMAIN),
        }
    }

    fn mac(&self, sender: &str, exp: i64) -> Option<Hmac<Sha256>> {
        let mut mac = self.mac.clone()?;
        // The expiry is all digits, so the two cannot run into each other.
        mac.update(format!("{exp}.{sender}").as_bytes());
        Some(mac)
    }

    /// `expiry.signature.sender`. `None` only if the signer could not be keyed.
    pub fn issue(&self, sender: &str, now: i64) -> Option<String> {
        let exp = now.saturating_add(SESSION_TTL_SECS);
        let signature = hex::encode(self.mac(sender, exp)?.finalize().into_bytes());
        Some(format!("{exp}.{signature}.{sender}"))
    }

    /// The sender and expiry of a genuine, unexpired token.
    pub fn verify<'t>(&self, token: &'t str, now: i64) -> Option<(&'t str, i64)> {
        if token.len() > MAX_TOKEN_BYTES {
            return None;
        }
        let mut parts = token.splitn(3, '.');
        let (exp, signature, sender) = (parts.next()?, parts.next()?, parts.next()?);
        let exp: i64 = exp.parse().ok()?;
        let signature = hex::decode(signature).ok()?;
        self.mac(sender, exp)?.verify_slice(&signature).ok()?;
        (now <= exp).then_some((sender, exp))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_what_it_signed_until_it_expires() {
        let s = MediaSigner::new(b"app-secret");
        let sig = s.sign(7, 1000).unwrap();
        assert!(s.verify(7, 1000, &sig, 1000));
        assert!(!s.verify(7, 1000, &sig, 1001), "expired");
        assert!(!s.verify(8, 1000, &sig, 0), "other reel");
        assert!(!s.verify(7, 9999, &sig, 0), "extended expiry");
        assert!(!s.verify(7, 1000, &sig[..32], 0), "truncated");
        assert!(!s.verify(7, 1000, "", 0));
        assert!(!s.verify(7, 1000, "zz", 0));
        assert!(!MediaSigner::new(b"other").verify(7, 1000, &sig, 0));
    }

    #[test]
    fn key_is_not_the_app_secret() {
        let mut raw = keyed(b"app-secret").unwrap();
        raw.update(b"7.1000");
        let direct = hex::encode(raw.finalize().into_bytes());
        assert_ne!(
            MediaSigner::new(b"app-secret").sign(7, 1000).unwrap(),
            direct
        );
    }

    #[test]
    fn a_session_names_one_person_until_it_expires() {
        let s = SessionSigner::new(b"app-secret");
        let token = s.issue("17.5", 100).unwrap();
        let exp = 100 + SESSION_TTL_SECS;
        assert_eq!(s.verify(&token, exp), Some(("17.5", exp)));
        assert_eq!(s.verify(&token, exp + 1), None, "expired");
        assert_eq!(s.verify(&token.replace("17.5", "18"), 100), None);
        let later = token.replacen(&exp.to_string(), &(exp + 9).to_string(), 1);
        assert_eq!(s.verify(&later, 100), None, "extended expiry");
        assert_eq!(SessionSigner::new(b"other").verify(&token, 100), None);
        for junk in ["", ".", "..", "1.zz.a", &"9".repeat(1000)] {
            assert_eq!(s.verify(junk, 0), None);
        }
    }

    #[test]
    fn url_shape() {
        let s = MediaSigner::new(b"k");
        let url = s.url("https://x.example", 3, 100).unwrap();
        assert!(
            url.starts_with("https://x.example/media/3?exp=1000&sig="),
            "{url}"
        );
    }
}
