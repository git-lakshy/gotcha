//! Speech to text. Owned by the pipeline builder.

use std::path::Path;

use async_trait::async_trait;

use crate::error::StageError;

#[async_trait]
pub trait Transcriber: Send + Sync {
    /// `wav` is 16 kHz mono PCM. Returns "" when there is nothing to report.
    async fn transcribe(&self, wav: &Path) -> Result<String, StageError>;
}

pub struct NoTranscriber;

#[async_trait]
impl Transcriber for NoTranscriber {
    async fn transcribe(&self, _wav: &Path) -> Result<String, StageError> {
        Ok(String::new())
    }
}

/// `NoTranscriber` when `model` is `None`. Errors if a model is configured but cannot be used
/// (missing file, or built without the `whisper` feature).
pub fn build_transcriber(model: Option<&Path>) -> anyhow::Result<std::sync::Arc<dyn Transcriber>> {
    match model {
        None => Ok(std::sync::Arc::new(NoTranscriber)),
        Some(path) => load(path),
    }
}

#[cfg(not(feature = "whisper"))]
fn load(_path: &Path) -> anyhow::Result<std::sync::Arc<dyn Transcriber>> {
    anyhow::bail!(
        "WHISPER_MODEL is set but this build has no speech to text; \
         build with `--features whisper` or unset WHISPER_MODEL"
    )
}

#[cfg(feature = "whisper")]
fn load(path: &Path) -> anyhow::Result<std::sync::Arc<dyn Transcriber>> {
    Ok(std::sync::Arc::new(whisper::Whisper::load(path)?))
}

/// The 16 kHz mono 16-bit PCM WAV files that `media::extract_audio` writes.
#[cfg(any(feature = "whisper", test))]
mod wav {
    /// Ten minutes: twice what `extract_audio` produces.
    pub const MAX_SAMPLES: usize = 16_000 * 600;

    pub fn parse(bytes: &[u8]) -> Result<Vec<f32>, &'static str> {
        if bytes.get(..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
            return Err("not a WAV file");
        }
        let mut rest = bytes.get(12..).unwrap_or_default();
        let mut format_ok = false;
        while let (Some(id), Some(size)) = (rest.get(..4), rest.get(4..8)) {
            let size = size.try_into().map_or(0, u32::from_le_bytes) as usize;
            let body = rest.get(8..).unwrap_or_default();
            if id == b"data" {
                if !format_ok {
                    return Err("WAV data before its format");
                }
                // A truncated or streamed file declares more than it holds.
                let data = body.get(..size).unwrap_or(body);
                return Ok(data
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .take(MAX_SAMPLES)
                    .map(|s| f32::from(i16::from_le_bytes(*s)) / 32768.0)
                    .collect());
            }
            if id == b"fmt " {
                let field = |at: usize| {
                    body.get(at..at + 2)
                        .and_then(|b| b.try_into().ok())
                        .map(u16::from_le_bytes)
                };
                let rate = body
                    .get(4..8)
                    .and_then(|b| b.try_into().ok())
                    .map(u32::from_le_bytes);
                format_ok = matches!(field(0), Some(1 | 0xfffe))
                    && field(2) == Some(1)
                    && rate == Some(16_000)
                    && field(14) == Some(16);
                if !format_ok {
                    return Err("WAV is not 16 kHz mono 16-bit PCM");
                }
            }
            // Chunks are padded to an even length.
            let next = size.saturating_add(size & 1);
            rest = body.get(next..).unwrap_or_default();
        }
        Err("WAV has no data")
    }
}

#[cfg(feature = "whisper")]
mod whisper {
    use std::{path::Path, sync::Arc};

    use anyhow::{Context, anyhow, bail};
    use async_trait::async_trait;
    use tokio::{io::AsyncReadExt, sync::Semaphore};
    use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

    use super::{Transcriber, wav};
    use crate::{error::StageError, types::truncate};

    const MAX_WAV_BYTES: u64 = (wav::MAX_SAMPLES * 2 + 4096) as u64;
    const MAX_TRANSCRIPT_BYTES: usize = 20_000;
    /// Below a tenth of a second there is nothing to hear.
    const MIN_SAMPLES: usize = 1_600;

    pub struct Whisper {
        context: Arc<WhisperContext>,
        /// Inference uses every core it is given, so run one at a time.
        busy: Arc<Semaphore>,
        threads: i32,
    }

    impl Whisper {
        pub fn load(path: &Path) -> anyhow::Result<Self> {
            if !path.is_file() {
                bail!("whisper model {} does not exist", path.display());
            }
            // Without a whisper-rs log backend this discards whisper.cpp's stderr output.
            whisper_rs::install_logging_hooks();
            let context =
                WhisperContext::new_with_params(path, WhisperContextParameters::default())
                    .with_context(|| format!("cannot load whisper model {}", path.display()))?;
            let cores = std::thread::available_parallelism().map_or(4, usize::from);
            Ok(Self {
                context: Arc::new(context),
                busy: Arc::new(Semaphore::new(1)),
                threads: i32::try_from(cores.min(8)).unwrap_or(4),
            })
        }
    }

    fn infer(context: &WhisperContext, threads: i32, audio: &[f32]) -> anyhow::Result<String> {
        let mut state = context.create_state().context("whisper state")?;
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        // `None` detects the language and then transcribes it. `set_detect_language`
        // would stop after detection.
        params.set_language(None);
        params.set_translate(false);
        params.set_no_context(true);
        params.set_suppress_nst(true);
        params.set_n_threads(threads);
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        state.full(params, audio).context("whisper inference")?;

        let mut text = String::new();
        for segment in state.as_iter() {
            let piece = segment.to_str_lossy().context("whisper segment")?;
            let piece = piece.trim();
            if piece.is_empty() {
                continue;
            }
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(piece);
            if text.len() >= MAX_TRANSCRIPT_BYTES {
                break;
            }
        }
        Ok(truncate(&text, MAX_TRANSCRIPT_BYTES).to_string())
    }

    #[async_trait]
    impl Transcriber for Whisper {
        async fn transcribe(&self, wav: &Path) -> Result<String, StageError> {
            let mut bytes = Vec::new();
            tokio::fs::File::open(wav)
                .await
                .map_err(StageError::transient)?
                .take(MAX_WAV_BYTES)
                .read_to_end(&mut bytes)
                .await
                .map_err(StageError::transient)?;
            let audio = wav::parse(&bytes).map_err(|e| StageError::Permanent(anyhow!(e)))?;
            if audio.len() < MIN_SAMPLES {
                return Ok(String::new());
            }
            let permit = self
                .busy
                .clone()
                .acquire_owned()
                .await
                .map_err(StageError::transient)?;
            let context = self.context.clone();
            let threads = self.threads;
            tokio::task::spawn_blocking(move || {
                // Held until inference ends, even if the caller stops waiting.
                let _permit = permit;
                infer(&context, threads, &audio)
            })
            .await
            .map_err(StageError::permanent)?
            // Failures here are memory or GPU trouble, not a property of the audio.
            .map_err(StageError::Transient)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav_file(rate: u32, channels: u16, data: &[u8], extra: &[u8]) -> Vec<u8> {
        let mut out = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        out.extend(16u32.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(channels.to_le_bytes());
        out.extend(rate.to_le_bytes());
        out.extend((rate * 2).to_le_bytes());
        out.extend(2u16.to_le_bytes());
        out.extend(16u16.to_le_bytes());
        out.extend(extra);
        out.extend(b"data");
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        out
    }

    #[test]
    fn reads_pcm_and_skips_other_chunks() {
        // An odd-sized chunk is followed by a pad byte.
        let list = b"LIST\x03\0\0\0abc\0";
        let bytes = wav_file(16_000, 1, &[0, 0, 0, 0x40, 0, 0x80, 7], list);
        assert_eq!(wav::parse(&bytes).unwrap(), vec![0.0, 0.5, -1.0]);
    }

    #[test]
    fn rejects_other_formats_and_garbage() {
        assert!(wav::parse(&wav_file(44_100, 1, &[0, 0], b"")).is_err());
        assert!(wav::parse(&wav_file(16_000, 2, &[0, 0], b"")).is_err());
        assert!(wav::parse(b"").is_err());
        assert!(wav::parse(b"RIFF\0\0\0\0WAVE").is_err());
        assert!(wav::parse(b"RIFF\0\0\0\0WAVEjunk\xff\xff\xff\xff").is_err());
        assert!(wav::parse(b"RIFF\0\0\0\0WAVEdata\x02\0\0\0\0\0").is_err());
    }

    #[test]
    fn oversized_data_length_is_tolerated() {
        let mut bytes = wav_file(16_000, 1, &[0, 0x40], b"");
        let at = bytes.len() - 6;
        bytes[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(wav::parse(&bytes).unwrap(), vec![0.5]);
    }

    #[tokio::test]
    async fn no_model_means_no_transcript() {
        let t = build_transcriber(None).unwrap();
        assert_eq!(t.transcribe(Path::new("/nonexistent")).await.unwrap(), "");
    }

    #[cfg(not(feature = "whisper"))]
    #[test]
    fn a_model_without_the_feature_is_an_error() {
        let err = build_transcriber(Some(Path::new("model.bin")))
            .err()
            .unwrap();
        assert!(err.to_string().contains("--features whisper"), "{err}");
    }

    #[cfg(feature = "whisper")]
    #[test]
    fn unusable_models_are_errors() {
        let err = build_transcriber(Some(Path::new("/nonexistent/model.bin")))
            .err()
            .unwrap();
        assert!(err.to_string().contains("does not exist"), "{err}");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("junk.bin");
        std::fs::write(&path, b"not a model").unwrap();
        assert!(build_transcriber(Some(&path)).is_err());
    }
}
