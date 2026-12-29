use std::{collections::HashSet, net::SocketAddr, path::PathBuf};

use anyhow::{Context, bail};

/// A value that must never appear in logs.
#[derive(Clone, Default)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmProvider {
    Anthropic,
    /// Google's Gemini, free up to a number of requests a day.
    Gemini,
    /// Cloudflare Workers AI, free up to a daily allowance.
    Cloudflare,
    /// A vision model on this machine or its container network.
    Local,
    Heuristic,
}

impl LlmProvider {
    pub fn name(self) -> &'static str {
        match self {
            Self::Anthropic => "claude",
            Self::Gemini => "gemini",
            Self::Cloudflare => "workers ai",
            Self::Local => "local model",
            Self::Heuristic => "keyword rules",
        }
    }
}

#[derive(Debug, Clone)]
pub struct InstagramConfig {
    pub app_secret: Secret,
    pub verify_token: Secret,
    pub access_token: Secret,
    /// Own account id; webhook events for any other recipient are ignored.
    pub account_id: Option<String>,
    pub api_base: String,
}

/// Cloudflare Workers AI: a model that sees and one that hears.
#[derive(Debug, Clone)]
pub struct WorkersAi {
    pub base_url: String,
    pub token: Secret,
    pub model: String,
}

/// Whoever is on it is let in when they write.
#[derive(Debug, Clone)]
pub struct WaitlistConfig {
    /// Where people join it.
    pub page: String,
    /// Shows the site that it is the bot asking.
    pub key: Secret,
}

#[derive(Debug, Clone)]
pub struct GeminiConfig {
    pub base_url: String,
    pub api_key: Secret,
    pub model: String,
}

/// Messages by way of Zernio's Meta app instead of one of our own.
#[derive(Debug, Clone)]
pub struct ZernioConfig {
    pub api_key: Secret,
    /// The Instagram account the bot speaks for. Without it nobody is answered.
    pub account_id: Option<String>,
    pub base_url: String,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub bind_addr: SocketAddr,
    /// `https://...` origin under which this server is reachable, without a trailing slash.
    pub public_base_url: Option<String>,
    pub api_token: Option<Secret>,
    pub allowed_senders: HashSet<String>,
    /// Anyone who messages the bot gets a library, not just `allowed_senders`.
    pub open_signup: bool,
    /// Without it people who are not in get no reply.
    pub waitlist: Option<WaitlistConfig>,
    /// Reels a day from one person who is not in `allowed_senders`.
    pub daily_limit: u32,
    /// How many people may join by themselves, `allowed_senders` not counted.
    pub max_people: u32,
    /// Look up the video behind a pasted Instagram link.
    pub open_links: bool,
    /// All of them work at the same time and stand in for each other.
    pub providers: Vec<LlmProvider>,
    pub anthropic_api_key: Option<Secret>,
    pub workers_ai: Option<WorkersAi>,
    pub gemini: Option<GeminiConfig>,
    /// For `Local`, when the server asks for a key.
    pub llm_api_key: Option<Secret>,
    pub llm_base_url: Option<String>,
    pub llm_model: String,
    pub llm_effort: String,
    pub geocoder: bool,
    pub geocoder_base_url: String,
    pub keep_videos: bool,
    pub max_video_bytes: u64,
    pub media_hosts: Vec<String>,
    pub instagram: Option<InstagramConfig>,
    pub zernio: Option<ZernioConfig>,
}

const MIN_API_TOKEN_LEN: usize = 32;

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let get = |k: &str| {
            get(k)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let flag = |k: &str, default: bool| -> anyhow::Result<bool> {
            match get(k).map(|v| v.to_ascii_lowercase()).as_deref() {
                None => Ok(default),
                Some("1" | "true" | "yes" | "on") => Ok(true),
                Some("0" | "false" | "no" | "off") => Ok(false),
                Some(_) => bail!("{k} must be true or false"),
            }
        };

        let api_token = get("API_TOKEN");
        if api_token
            .as_ref()
            .is_some_and(|t| t.len() < MIN_API_TOKEN_LEN)
        {
            bail!("API_TOKEN must be at least {MIN_API_TOKEN_LEN} characters");
        }

        let anthropic_api_key = get("ANTHROPIC_API_KEY").map(Secret);
        let workers_ai = match (get("WORKERS_AI_ACCOUNT"), get("WORKERS_AI_TOKEN")) {
            (None, None) => None,
            (Some(account), Some(token)) => {
                if account.len() != 32 || !account.bytes().all(|b| b.is_ascii_hexdigit()) {
                    bail!("WORKERS_AI_ACCOUNT must be the 32 character account id");
                }
                let base_url = get("WORKERS_AI_BASE_URL")
                    .map(trim_slash)
                    .unwrap_or_else(|| {
                        format!("https://api.cloudflare.com/client/v4/accounts/{account}/ai")
                    });
                Some(WorkersAi {
                    base_url,
                    token: Secret(token),
                    model: get("WORKERS_AI_MODEL")
                        .unwrap_or_else(|| "@cf/google/gemma-4-26b-a4b-it".into()),
                })
            }
            _ => bail!("set both WORKERS_AI_ACCOUNT and WORKERS_AI_TOKEN, or neither"),
        };
        let gemini = get("GEMINI_API_KEY").map(|key| GeminiConfig {
            base_url: get("GEMINI_BASE_URL")
                .map(trim_slash)
                .unwrap_or_else(|| "https://generativelanguage.googleapis.com/v1beta".into()),
            api_key: Secret(key),
            model: get("GEMINI_MODEL").unwrap_or_else(|| "gemini-3.5-flash-lite".into()),
        });

        let has_keys = [
            (LlmProvider::Cloudflare, workers_ai.is_some()),
            (LlmProvider::Gemini, gemini.is_some()),
            (LlmProvider::Anthropic, anthropic_api_key.is_some()),
        ];
        let mut providers = Vec::new();
        for name in get("LLM_PROVIDER")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            let provider = match name {
                "cloudflare" => LlmProvider::Cloudflare,
                "gemini" => LlmProvider::Gemini,
                "anthropic" => LlmProvider::Anthropic,
                "local" => LlmProvider::Local,
                "heuristic" => LlmProvider::Heuristic,
                _ => bail!(
                    "LLM_PROVIDER takes cloudflare, gemini, anthropic, local or heuristic, separated by commas"
                ),
            };
            if has_keys.contains(&(provider, false)) {
                bail!("LLM_PROVIDER names {name}, which has no key set");
            }
            if provider == LlmProvider::Local && get("LLM_BASE_URL").is_none() {
                bail!("LLM_PROVIDER=local needs LLM_BASE_URL");
            }
            if !providers.contains(&provider) {
                providers.push(provider);
            }
        }
        if providers.is_empty() {
            providers.extend(has_keys.iter().filter(|(_, set)| *set).map(|(p, _)| *p));
        }
        if providers.is_empty() {
            providers.push(LlmProvider::Heuristic);
        }

        let instagram = match (
            get("IG_APP_SECRET"),
            get("IG_VERIFY_TOKEN"),
            get("IG_ACCESS_TOKEN"),
        ) {
            (None, None, None) => None,
            (Some(app_secret), Some(verify_token), Some(access_token)) => Some(InstagramConfig {
                app_secret: Secret(app_secret),
                verify_token: Secret(verify_token),
                access_token: Secret(access_token),
                account_id: get("IG_ACCOUNT_ID"),
                api_base: trim_slash(
                    get("IG_API_BASE")
                        .unwrap_or_else(|| "https://graph.instagram.com/v27.0".into()),
                ),
            }),
            _ => bail!("set all of IG_APP_SECRET, IG_VERIFY_TOKEN and IG_ACCESS_TOKEN, or none"),
        };

        let zernio = get("ZERNIO_API_KEY").map(|key| ZernioConfig {
            api_key: Secret(key),
            account_id: get("ZERNIO_ACCOUNT_ID"),
            base_url: get("ZERNIO_BASE_URL")
                .map(trim_slash)
                .unwrap_or_else(|| "https://api.zernio.com/v2".into()),
        });
        if zernio.is_some() && instagram.is_some() {
            bail!("set either ZERNIO_API_KEY or the IG_ settings, not both");
        }

        let public_base_url = get("PUBLIC_BASE_URL").map(trim_slash);
        if let Some(u) = &public_base_url {
            let parsed = url::Url::parse(u).context("PUBLIC_BASE_URL is not a URL")?;
            if parsed.scheme() != "https" || parsed.query().is_some() || parsed.fragment().is_some()
            {
                bail!("PUBLIC_BASE_URL must be a plain https URL");
            }
        }

        let waitlist = match (get("WAITLIST_URL"), get("WAITLIST_KEY")) {
            (None, None) => None,
            (Some(page), Some(key)) => {
                let url = url::Url::parse(&page).context("WAITLIST_URL is not a URL")?;
                let local = matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback());
                if url.scheme() != "https" && !local {
                    bail!("WAITLIST_URL must be an https URL");
                }
                let key = Secret(key);
                Some(WaitlistConfig { page, key })
            }
            _ => bail!("set both WAITLIST_URL and WAITLIST_KEY, or neither"),
        };

        let max_video_mb: u64 = match get("MAX_VIDEO_MB") {
            None => 100,
            Some(v) => v.parse().context("MAX_VIDEO_MB must be a number")?,
        };
        if !(1..=1024).contains(&max_video_mb) {
            bail!("MAX_VIDEO_MB must be between 1 and 1024");
        }

        let list = |v: String| -> Vec<String> {
            v.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        };
        let media_hosts: Vec<String> = list(
            get("MEDIA_HOSTS").unwrap_or_else(|| "fbsbx.com,fbcdn.net,cdninstagram.com".into()),
        )
        .into_iter()
        .map(|h| h.trim_start_matches('.').to_ascii_lowercase())
        .collect();
        if media_hosts.iter().any(|h| !h.contains('.')) {
            bail!("MEDIA_HOSTS entries must be domain names");
        }

        Ok(Self {
            data_dir: get("DATA_DIR").unwrap_or_else(|| "data".into()).into(),
            bind_addr: get("BIND_ADDR")
                .unwrap_or_else(|| "127.0.0.1:8080".into())
                .parse()
                .context("BIND_ADDR must look like 127.0.0.1:8080")?,
            public_base_url,
            api_token: api_token.map(Secret),
            allowed_senders: list(get("ALLOWED_SENDER_IDS").unwrap_or_default())
                .into_iter()
                .collect(),
            open_signup: flag("OPEN_SIGNUP", false)?,
            waitlist,
            daily_limit: match get("DAILY_LIMIT") {
                None => 20,
                Some(v) => v.parse().context("DAILY_LIMIT must be a number")?,
            },
            max_people: match get("MAX_PEOPLE") {
                None => 50,
                Some(v) => v.parse().context("MAX_PEOPLE must be a number")?,
            },
            open_links: flag("OPEN_LINKS", true)?,
            llm_model: get("LLM_MODEL").unwrap_or_else(|| "claude-haiku-5-5".into()),
            providers,
            anthropic_api_key,
            workers_ai,
            gemini,
            llm_api_key: get("LLM_API_KEY").map(Secret),
            llm_base_url: get("LLM_BASE_URL").map(trim_slash),
            llm_effort: get("LLM_EFFORT").unwrap_or_else(|| "low".into()),
            geocoder: flag("GEOCODER", true)?,
            geocoder_base_url: trim_slash(
                get("GEOCODER_BASE_URL")
                    .unwrap_or_else(|| "https://nominatim.openstreetmap.org".into()),
            ),
            keep_videos: flag("KEEP_VIDEOS", true)?,
            max_video_bytes: max_video_mb * 1024 * 1024,
            media_hosts,
            instagram,
            zernio,
        })
    }
}

impl Config {
    /// What links handed out by the server are signed with.
    pub fn signing_secret(&self) -> Option<&Secret> {
        self.instagram
            .as_ref()
            .map(|i| &i.app_secret)
            .or(self.zernio.as_ref().map(|z| &z.api_key))
    }

    /// Whether this person is in without a place on the waitlist.
    pub fn allows(&self, sender: &str) -> bool {
        self.open_signup || self.allowed_senders.contains(sender)
    }
}

fn trim_slash(s: String) -> String {
    s.trim_end_matches('/').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn load(pairs: &[(&str, &str)]) -> anyhow::Result<Config> {
        let map: HashMap<_, _> = pairs.iter().copied().collect();
        Config::from_lookup(|k| map.get(k).map(|v| v.to_string()))
    }

    #[test]
    fn defaults_are_local_and_closed() {
        let c = load(&[]).unwrap();
        assert!(c.bind_addr.ip().is_loopback());
        assert!(c.allowed_senders.is_empty());
        assert!(c.api_token.is_none() && c.instagram.is_none());
        assert!(!c.allows("1"), "nobody is let in by default");
        assert_eq!(c.providers, [LlmProvider::Heuristic]);
        assert_eq!(c.llm_model, "claude-haiku-5-5");
    }

    #[test]
    fn rejects_unsafe_settings() {
        assert!(load(&[("API_TOKEN", "short")]).is_err());
        assert!(load(&[("PUBLIC_BASE_URL", "http://x.example")]).is_err());
        assert!(load(&[("IG_APP_SECRET", "s")]).is_err());
        assert!(load(&[("MEDIA_HOSTS", "com")]).is_err());
        assert!(load(&[("MAX_VIDEO_MB", "0")]).is_err());
        assert!(load(&[("LLM_PROVIDER", "anthropic")]).is_err());
        assert!(load(&[("LLM_PROVIDER", "local")]).is_err());
        assert!(load(&[("LLM_PROVIDER", "cloudflare")]).is_err());
        assert!(load(&[("LLM_PROVIDER", "gemini,heuristic")]).is_err());
        assert!(load(&[("WORKERS_AI_TOKEN", "t")]).is_err());
        assert!(load(&[("WORKERS_AI_TOKEN", "t"), ("WORKERS_AI_ACCOUNT", "../me")]).is_err());
        let account = "0123456789abcdef0123456789abcdef";
        let c = load(&[("WORKERS_AI_TOKEN", "t"), ("WORKERS_AI_ACCOUNT", account)]).unwrap();
        assert_eq!(c.providers, [LlmProvider::Cloudflare]);
        assert!(
            c.workers_ai
                .unwrap()
                .base_url
                .ends_with(&format!("/{account}/ai"))
        );
        let both = [
            ("WORKERS_AI_TOKEN", "t"),
            ("WORKERS_AI_ACCOUNT", account),
            ("GEMINI_API_KEY", "g"),
        ];
        let c = load(&both).unwrap();
        assert_eq!(c.providers, [LlmProvider::Cloudflare, LlmProvider::Gemini]);
        let c = load(&[&both[..], &[("LLM_PROVIDER", " Gemini ")]].concat()).unwrap();
        assert_eq!(c.providers, [LlmProvider::Gemini]);
        assert!(load(&[("DAILY_LIMIT", "-1")]).is_err());
        assert!(load(&[("WAITLIST_URL", "https://x.example")]).is_err());
        let plain = [("WAITLIST_URL", "http://x.example"), ("WAITLIST_KEY", "k")];
        assert!(load(&plain).is_err());
    }

    #[test]
    fn ignores_the_inherited_anthropic_base_url() {
        let c = load(&[("ANTHROPIC_BASE_URL", "https://proxy.example")]).unwrap();
        assert_eq!(c.llm_base_url, None);
    }

    #[test]
    fn secrets_do_not_print() {
        let c = load(&[("ANTHROPIC_API_KEY", "sk-very-secret")]).unwrap();
        assert!(!format!("{c:?}").contains("very-secret"));
    }
}
