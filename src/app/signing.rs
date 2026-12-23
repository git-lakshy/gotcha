//! Signed, expiring media URLs, so Instagram can fetch a video without a login.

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

impl MediaSigner {
    pub fn new(app_secret: &[u8]) -> Self {
        let derived = keyed(app_secret).map(|mut mac| {
            mac.update(DOMAIN);
            mac.finalize().into_bytes()
        });
        // HMAC accepts any key length; if that ever changed, no link would verify.
        Self {
            mac: derived.and_then(|key| keyed(&key)),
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
    fn url_shape() {
        let s = MediaSigner::new(b"k");
        let url = s.url("https://x.example", 3, 100).unwrap();
        assert!(
            url.starts_with("https://x.example/media/3?exp=1000&sig="),
            "{url}"
        );
    }
}
