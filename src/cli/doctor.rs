//! Checks settings and tools, without ever printing a secret.

use std::sync::Arc;

use anyhow::bail;

use reel_bot::{
    app::text,
    config::{Config, LlmProvider},
    instagram::{Meta, public},
    media,
};

use super::setup::{build_geocoder, build_services, open_store};

/// Says what is missing without ever printing a secret.
pub(super) async fn doctor() -> anyhow::Result<()> {
    let config = match Config::from_env() {
        Ok(config) => config,
        Err(e) => bail!("configuration: {e:#}"),
    };
    let mut broken = false;

    match open_store(&config).and_then(|_| Ok(tempfile::tempfile_in(&config.data_dir)?)) {
        Ok(_) => {
            report(true, "data directory", config.data_dir.display());
        }
        Err(e) => broken |= !report(false, "data directory", format!("{e:#}")),
    }
    match media::check_tools().await {
        Ok(()) => {
            report(true, "ffmpeg", "ffmpeg and ffprobe run");
        }
        Err(e) => broken |= !report(false, "ffmpeg", format!("{e:#}")),
    }
    let ears = match (&config.workers_ai, &config.gemini) {
        (Some(_), _) => Some("Whisper on Cloudflare Workers AI"),
        (None, Some(_)) => Some("Gemini listens as it looks"),
        (None, None) => None,
    };
    report(
        ears.is_some(),
        "ears",
        ears.unwrap_or("no speech model: what is said in reels is not indexed"),
    );
    // Built as `serve` would build them; nothing is contacted.
    let instagram = config
        .instagram
        .as_ref()
        .map(|i| Meta::new(&i.api_base, i.access_token.clone()).map(Arc::new));
    let built = instagram
        .transpose()
        .and_then(|client| build_services(&config, client))
        .and_then(|_| build_geocoder(&config));
    if let Err(e) = built {
        broken |= !report(false, "settings", text::redact_queries(&format!("{e:#}")));
    }
    for provider in &config.providers {
        let model = match provider {
            LlmProvider::Heuristic => None,
            LlmProvider::Cloudflare => config.workers_ai.as_ref().map(|w| &w.model),
            LlmProvider::Gemini => config.gemini.as_ref().map(|g| &g.model),
            LlmProvider::Anthropic | LlmProvider::Local => Some(&config.llm_model),
        };
        match model {
            Some(model) => report(true, "eyes", format!("{}, {model}", provider.name())),
            None => report(
                false,
                "eyes",
                "no model: videos are not looked at. Set GEMINI_API_KEY, or WORKERS_AI_ACCOUNT and WORKERS_AI_TOKEN (both free)",
            ),
        };
    }
    if config.open_links {
        let runs = public::available().await;
        report(
            runs,
            "links",
            if runs {
                "pasted links are opened with yt-dlp"
            } else {
                "yt-dlp does not run here; install it or set OPEN_LINKS=false"
            },
        );
    }
    match &config.instagram {
        _ if config.zernio.is_some() => {
            let account = config.zernio.as_ref().and_then(|z| z.account_id.as_deref());
            report(
                account.is_some(),
                "instagram",
                account.map_or("ZERNIO_ACCOUNT_ID not set (run whoami)".into(), |id| {
                    format!("by way of Zernio, account {id}")
                }),
            );
        }
        Some(i) => {
            report(
                true,
                "instagram",
                if i.webhook.is_some() {
                    "your own Meta app: messages are delivered here"
                } else {
                    "your own Meta app: messages are asked for with its token"
                },
            );
            report(
                i.account_id.is_some(),
                "account id",
                i.account_id
                    .as_deref()
                    .unwrap_or("IG_ACCOUNT_ID not set (run whoami)"),
            );
        }
        None => {
            report(
                false,
                "instagram",
                "not connected: set ZERNIO_API_KEY (no Meta app needed), or IG_ACCESS_TOKEN",
            );
        }
    }
    report(
        config.open_signup || !config.allowed_senders.is_empty(),
        "people",
        if config.open_signup {
            format!(
                "open to the first {}, {} reels a day each",
                config.max_people, config.daily_limit
            )
        } else {
            format!("{} in ALLOWED_SENDER_IDS", config.allowed_senders.len())
        },
    );
    report(
        config.waitlist_url.is_some(),
        "waitlist",
        config
            .waitlist_url
            .as_deref()
            .unwrap_or("WAITLIST_URL not set; people who are not in get no reply"),
    );
    report(
        config.public_base_url.is_some(),
        "public URL",
        config
            .public_base_url
            .as_deref()
            .unwrap_or("PUBLIC_BASE_URL not set; videos cannot be sent back"),
    );
    report(
        config.api_token.is_some(),
        "API",
        if config.api_token.is_some() {
            "enabled"
        } else {
            "API_TOKEN not set; /api is off"
        },
    );
    report(true, "geocoder", if config.geocoder { "on" } else { "off" });

    if broken {
        bail!("something needs fixing before the server can work");
    }
    Ok(())
}

fn report(ok: bool, what: &str, detail: impl std::fmt::Display) -> bool {
    println!(
        "{} {what}: {detail}",
        if ok { "ok     " } else { "MISSING" }
    );
    ok
}
