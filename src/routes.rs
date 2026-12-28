//! The models that look at reels, side by side. Each has an allowance of its own:
//! when one is used up or fails, the others stand in.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
};

use anyhow::anyhow;

use crate::{
    config::{Config, LlmProvider},
    error::StageError,
    extract::{Extractor, build_extractor, gemini::Gemini},
    media,
    transcribe::{Transcriber, build_transcriber},
    types::{Extraction, ExtractionInput, now, truncate},
};

const MAX_TRANSCRIPT_BYTES: usize = 20_000;

enum Senses {
    /// One model listens, then another looks.
    Apart {
        eyes: Arc<dyn Extractor>,
        ears: Arc<dyn Transcriber>,
    },
    /// One model does both in one request.
    Together(Gemini),
}

pub struct Route {
    name: &'static str,
    senses: Senses,
    /// Unix seconds at which it has a new allowance.
    rests_until: AtomicI64,
}

impl Route {
    fn with(name: &'static str, senses: Senses) -> Self {
        Self {
            name,
            senses,
            rests_until: AtomicI64::new(0),
        }
    }

    pub fn new(name: &'static str, eyes: Arc<dyn Extractor>, ears: Arc<dyn Transcriber>) -> Self {
        Self::with(name, Senses::Apart { eyes, ears })
    }

    /// `heard` receives the transcript, also when looking then fails.
    async fn watch(
        &self,
        input: ExtractionInput<'_>,
        wav: Option<&Path>,
        heard: &mut String,
        last: bool,
    ) -> Result<Extraction, StageError> {
        match &self.senses {
            Senses::Apart { eyes, ears } => {
                if let (Some(wav), true) = (wav, heard.is_empty()) {
                    match ears.transcribe(wav).await {
                        Ok(text) => keep(heard, &text),
                        Err(e) if e.worth_waiting(last) => return Err(e),
                        Err(_) => tracing::warn!(model = self.name, "going on without the speech"),
                    }
                }
                let transcript = if heard.is_empty() {
                    input.transcript
                } else {
                    heard
                };
                eyes.extract(ExtractionInput {
                    transcript,
                    ..input
                })
                .await
            }
            Senses::Together(gemini) => {
                let speech = match wav {
                    Some(wav) => Some(media::compress_speech(wav).await?),
                    None => None,
                };
                let (extraction, text) = gemini.watch(input, speech.as_deref()).await?;
                keep(heard, &text);
                Ok(extraction)
            }
        }
    }
}

fn keep(heard: &mut String, text: &str) {
    let text = truncate(text.trim(), MAX_TRANSCRIPT_BYTES);
    if !text.is_empty() {
        *heard = text.to_string();
    }
}

/// Which of two failures decides what happens to the reel: the one that leaves the
/// most hope of a real answer. The last go cannot wait for a failure to pass, but
/// can still wait for a new allowance.
fn hopeful(a: StageError, b: StageError, last: bool) -> StageError {
    use StageError::{Later, Permanent, Transient};
    match (a, b) {
        (Later(x, e), Later(y, f)) => {
            if x <= y {
                Later(x, e)
            } else {
                Later(y, f)
            }
        }
        (e @ Later(..), Transient(_)) | (Transient(_), e @ Later(..)) if last => e,
        (e @ Transient(_), _) | (_, e @ Transient(_)) => e,
        (e @ Later(..), Permanent(_)) | (Permanent(_), e) => e,
    }
}

/// Shows a reel to the models, starting with number `home`.
pub async fn watch(
    routes: &[Route],
    home: usize,
    input: ExtractionInput<'_>,
    wav: Option<&Path>,
    heard: &mut String,
    last: bool,
    redact: impl Fn(&StageError) -> String,
) -> Result<Extraction, StageError> {
    let mut failure: Option<StageError> = None;
    let turn = routes.iter().cycle().skip(home % routes.len().max(1));
    for route in turn.take(routes.len()) {
        let rests_until = route.rests_until.load(Ordering::Relaxed);
        let error = if rests_until > now() {
            StageError::Later(rests_until, anyhow!("{} has no allowance left", route.name))
        } else {
            match route.watch(input, wav, heard, last).await {
                Ok(extraction) => {
                    tracing::info!(model = route.name, "watched");
                    return Ok(extraction);
                }
                Err(e) => {
                    tracing::warn!(model = route.name, error = %redact(&e), "could not watch");
                    if let StageError::Later(at, _) = &e {
                        route.rests_until.store(*at, Ordering::Relaxed);
                    }
                    e
                }
            }
        };
        failure = Some(match failure {
            Some(before) => hopeful(before, error, last),
            None => error,
        });
    }
    Err(failure.unwrap_or_else(|| StageError::Permanent(anyhow!("no model is set"))))
}

pub fn build_routes(config: &Config) -> anyhow::Result<Vec<Route>> {
    let ears = build_transcriber(config)?;
    config
        .providers
        .iter()
        .map(|provider| {
            Ok(match (provider, &config.gemini) {
                (LlmProvider::Gemini, Some(gemini)) => {
                    Route::with(provider.name(), Senses::Together(Gemini::new(gemini)?))
                }
                _ => Route::new(
                    provider.name(),
                    build_extractor(provider, config)?,
                    ears.clone(),
                ),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_failure_with_most_hope_decides() {
        let later = |at| StageError::Later(at, anyhow!("later"));
        let transient = || StageError::Transient(anyhow!("busy"));
        let permanent = || StageError::Permanent(anyhow!("no"));
        assert!(matches!(
            hopeful(later(9), later(5), false),
            StageError::Later(5, _)
        ));
        for (a, b) in [(later(9), transient()), (transient(), later(9))] {
            assert!(matches!(hopeful(a, b, false), StageError::Transient(_)));
        }
        for (a, b) in [
            (later(9), transient()),
            (transient(), later(9)),
            (later(9), permanent()),
            (permanent(), later(9)),
        ] {
            assert!(matches!(hopeful(a, b, true), StageError::Later(9, _)));
        }
        assert!(hopeful(permanent(), transient(), false).is_transient());
        assert!(!hopeful(permanent(), permanent(), false).is_transient());
    }
}
