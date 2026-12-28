//! ffmpeg and ffprobe. Inputs are untrusted files: restrict demuxers and
//! protocols, bound run time and output size.

use std::{ffi::OsString, path::Path, process::Stdio, time::Duration};

use anyhow::anyhow;
use futures_util::{StreamExt, stream};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

use crate::error::StageError;

#[derive(Debug, Clone, Copy)]
pub struct MediaInfo {
    pub duration_secs: f64,
    pub has_video: bool,
    pub has_audio: bool,
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const FRAME_TIMEOUT: Duration = Duration::from_secs(30);
const FRAMES_TIMEOUT: Duration = Duration::from_secs(150);
const AUDIO_TIMEOUT: Duration = Duration::from_secs(120);
const COMPRESS_TIMEOUT: Duration = Duration::from_secs(600);

/// Far more than `MAX_AUDIO_SECS` of speech comes to.
const MAX_SPEECH_BYTES: usize = 4 * 1024 * 1024;
const MAX_AUDIO_SECS: u32 = 300;
/// Longer videos are refused by `compress_video` rather than silently cut.
const MAX_COMPRESS_SECS: f64 = 900.0;
/// Frames are spread over at most this much, whatever the header claims.
const MAX_SPREAD_SECS: f64 = 900.0;
const MAX_FRAMES: u32 = 60;
/// ffmpeg processes at once: seeking to each frame beats decoding everything.
const FRAMES_AT_ONCE: usize = 4;
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
const STDERR_TAIL: usize = 1024;

const THREADS: &str = "2";
const MAX_PIXELS: &str = "64000000";
const MAX_ALLOC: &str = "536870912";
/// Decoders an input may use. Everything else in ffmpeg is unneeded attack surface.
const CODECS: &str = "h264,hevc,vp8,libvpx,vp9,libvpx-vp9,av1,libdav1d,mpeg4,h263,mjpeg,png,webp,\
aac,aac_fixed,mp3,mp3float,opus,libopus,vorbis,libvorbis,flac,alac,ac3,eac3,\
pcm_s16le,pcm_s16be,pcm_u8,pcm_f32le";

/// The container, decided from the file's first bytes. The extension is never
/// trusted, so a playlist or concat script disguised as a video gets nowhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Container {
    Mov,
    Matroska,
    Avi,
    Ogg,
    Jpeg,
    Png,
    Webp,
}

impl Container {
    fn demuxer(self) -> &'static str {
        match self {
            Self::Mov => "mov",
            Self::Matroska => "matroska",
            Self::Avi => "avi",
            Self::Ogg => "ogg",
            Self::Jpeg => "jpeg_pipe",
            Self::Png => "png_pipe",
            Self::Webp => "webp_pipe",
        }
    }

    fn is_image(self) -> bool {
        matches!(self, Self::Jpeg | Self::Png | Self::Webp)
    }

    fn from_magic(head: &[u8]) -> Option<Self> {
        let at = |from: usize, sig: &[u8]| head.get(from..from + sig.len()) == Some(sig);
        if [
            b"ftyp", b"moov", b"mdat", b"free", b"wide", b"skip", b"pnot",
        ]
        .iter()
        .any(|b| at(4, *b))
        {
            Some(Self::Mov)
        } else if at(0, &[0x1a, 0x45, 0xdf, 0xa3]) {
            Some(Self::Matroska)
        } else if at(0, b"RIFF") && at(8, b"AVI ") {
            Some(Self::Avi)
        } else if at(0, b"RIFF") && at(8, b"WEBP") {
            Some(Self::Webp)
        } else if at(0, b"OggS") {
            Some(Self::Ogg)
        } else if at(0, &[0xff, 0xd8, 0xff]) {
            Some(Self::Jpeg)
        } else if at(0, b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else {
            None
        }
    }
}

async fn sniff(input: &Path) -> Result<Container, StageError> {
    let io = |e: std::io::Error| {
        let not_found = e.kind() == std::io::ErrorKind::NotFound;
        let e = anyhow::Error::new(e).context("cannot read media file");
        if not_found {
            StageError::Permanent(e)
        } else {
            StageError::Transient(e)
        }
    };
    // A FIFO or device would block or never end.
    if !tokio::fs::metadata(input).await.map_err(io)?.is_file() {
        return Err(StageError::Permanent(anyhow!("media path is not a file")));
    }
    let file = tokio::fs::File::open(input).await.map_err(io)?;
    let mut head = Vec::with_capacity(16);
    file.take(16).read_to_end(&mut head).await.map_err(io)?;
    Container::from_magic(&head)
        .ok_or_else(|| StageError::Permanent(anyhow!("unsupported media type")))
}

/// `file:` keeps names such as `-x.mp4` or `concat:a|b` from being read as
/// options or protocols.
fn file_arg(path: &Path) -> OsString {
    let mut arg = OsString::from("file:");
    arg.push(path);
    arg
}

fn args<const N: usize>(list: [&str; N]) -> impl Iterator<Item = OsString> {
    list.into_iter().map(OsString::from)
}

fn input_args(container: Container, input: &Path) -> Vec<OsString> {
    let demuxer = container.demuxer();
    let mut a: Vec<OsString> = args([
        "-max_alloc",
        MAX_ALLOC,
        "-protocol_whitelist",
        "file,pipe",
        "-format_whitelist",
        demuxer,
        "-codec_whitelist",
        CODECS,
        "-max_pixels",
        MAX_PIXELS,
        "-max_streams",
        "32",
        "-threads",
        THREADS,
        "-f",
        demuxer,
    ])
    .collect();
    if container == Container::Mov {
        // External track references could name other local files.
        a.extend(args(["-enable_drefs", "0", "-use_absolute_path", "0"]));
    }
    a.push("-i".into());
    a.push(file_arg(input));
    a
}

fn ffmpeg_base() -> Vec<OsString> {
    args([
        "-hide_banner",
        "-nostdin",
        "-v",
        "error",
        "-filter_threads",
        "1",
        "-y",
    ])
    .collect()
}

async fn read_bounded(reader: impl AsyncRead + Unpin, limit: usize) -> Result<Vec<u8>, StageError> {
    let mut buf = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut buf)
        .await
        .map_err(StageError::transient)?;
    if buf.len() > limit {
        return Err(StageError::Permanent(anyhow!("tool output is too large")));
    }
    Ok(buf)
}

async fn read_tail(mut reader: impl AsyncRead + Unpin) -> Result<Vec<u8>, StageError> {
    let mut tail = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = reader
            .read(&mut chunk)
            .await
            .map_err(StageError::transient)?;
        if n == 0 {
            return Ok(tail);
        }
        tail.extend_from_slice(chunk.get(..n).unwrap_or_default());
        let excess = tail.len().saturating_sub(STDERR_TAIL);
        tail.drain(..excess);
    }
}

pub(crate) async fn run(
    program: &str,
    args: Vec<OsString>,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<u8>, StageError> {
    let mut child = Command::new(program)
        .args(args)
        // The tools parse hostile files: they get none of this process's
        // secrets, only what is needed to find them.
        .env_clear()
        .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            StageError::Transient(anyhow::Error::new(e).context(format!("cannot run {program}")))
        })?;
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(StageError::Transient(anyhow!(
            "{program} has no output pipes"
        )));
    };

    let work = async {
        let (out, err) = tokio::try_join!(read_bounded(stdout, limit), read_tail(stderr))?;
        let status = child.wait().await.map_err(StageError::transient)?;
        Ok::<_, StageError>((out, err, status))
    };
    let result = tokio::time::timeout(timeout, work).await;
    let (out, err, status) = match result {
        Ok(Ok(done)) => done,
        Ok(Err(e)) => {
            let _ = child.kill().await;
            return Err(e);
        }
        Err(_) => {
            let _ = child.kill().await;
            return Err(StageError::Transient(anyhow!("{program} timed out")));
        }
    };
    if status.success() {
        return Ok(out);
    }

    let message: String = String::from_utf8_lossy(&err)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let e = anyhow!("{program} failed ({status}): {}", message.trim());
    let machine_trouble = status.code().is_none()
        || [
            "No space left on device",
            "Cannot allocate memory",
            "Too many open files",
        ]
        .iter()
        .any(|s| message.contains(s));
    Err(if machine_trouble {
        StageError::Transient(e)
    } else {
        StageError::Permanent(e)
    })
}

#[derive(serde::Deserialize)]
struct ProbeOutput {
    #[serde(default)]
    streams: Vec<ProbeStream>,
    format: Option<ProbeFormat>,
}

#[derive(serde::Deserialize)]
struct ProbeStream {
    codec_type: Option<String>,
    duration: Option<String>,
    width: Option<u32>,
    #[serde(default)]
    disposition: ProbeDisposition,
}

#[derive(Default, serde::Deserialize)]
struct ProbeDisposition {
    #[serde(default)]
    attached_pic: i32,
}

#[derive(serde::Deserialize)]
struct ProbeFormat {
    duration: Option<String>,
}

fn parse_duration(s: Option<&str>) -> Option<f64> {
    s?.parse::<f64>().ok().filter(|d| d.is_finite() && *d > 0.0)
}

pub async fn probe(input: &Path) -> Result<MediaInfo, StageError> {
    let container = sniff(input).await?;
    let mut a: Vec<OsString> = args([
        "-v",
        "error",
        "-of",
        "json",
        "-show_entries",
        "format=duration:stream=codec_type,duration,width:stream_disposition=attached_pic",
    ])
    .collect();
    a.extend(input_args(container, input));
    let out = run("ffprobe", a, 256 * 1024, PROBE_TIMEOUT).await?;
    let parsed: ProbeOutput = serde_json::from_slice(&out).map_err(StageError::permanent)?;

    let is = |s: &ProbeStream, kind: &str| s.codec_type.as_deref() == Some(kind);
    // Cover art in an audio file is not a video, nor is a picture with no size.
    let video = parsed.streams.iter().find(|s| {
        is(s, "video") && s.disposition.attached_pic == 0 && s.width.is_some_and(|w| w > 0)
    });
    let has_audio = parsed.streams.iter().any(|s| is(s, "audio"));
    if video.is_none() && !has_audio {
        return Err(StageError::Permanent(anyhow!("no video or audio stream")));
    }
    let duration_secs = if container.is_image() {
        0.0
    } else {
        parse_duration(video.and_then(|v| v.duration.as_deref()))
            .or_else(|| parse_duration(parsed.format.as_ref().and_then(|f| f.duration.as_deref())))
            .unwrap_or(0.0)
    };
    Ok(MediaInfo {
        duration_secs,
        has_video: video.is_some(),
        has_audio,
    })
}

/// One picture of the frames at these times, side by side; without a time, the first.
async fn grab_frames(
    container: Container,
    input: &Path,
    times: &[f64],
    max_side: u32,
) -> Result<Vec<u8>, StageError> {
    let scale = format!(
        "scale=w='min(iw,{max_side})':h='min(ih,{max_side})':\
         force_original_aspect_ratio=decrease:out_range=full,format=yuvj420p"
    );
    let mut a = ffmpeg_base();
    if times.is_empty() {
        a.extend(input_args(container, input));
    }
    for at in times {
        a.push("-ss".into());
        a.push(format!("{at:.3}").into());
        a.extend(input_args(container, input));
    }
    let count = times.len().max(1);
    let mut filter = String::new();
    for i in 0..count {
        filter += &format!("[{i}:V:0]{scale}[f{i}];");
    }
    for i in 0..count {
        filter += &format!("[f{i}]");
    }
    filter += &match count {
        1 => "null[out]".to_string(),
        n => format!("hstack=inputs={n}[out]"),
    };
    a.push("-filter_complex".into());
    a.push(filter.into());
    a.extend(args([
        "-map",
        "[out]",
        "-frames:v",
        "1",
        "-c:v",
        "mjpeg",
        "-q:v",
        "4",
        "-threads",
        THREADS,
        "-f",
        "image2pipe",
        "pipe:1",
    ]));
    run("ffmpeg", a, MAX_FRAME_BYTES, FRAME_TIMEOUT).await
}

/// As `grab_frames`. A time past the end of the video would take its neighbours
/// with it, so then the first is taken alone.
async fn grab_some(
    container: Container,
    input: &Path,
    times: Vec<f64>,
    max_side: u32,
) -> Result<Vec<u8>, StageError> {
    match (
        grab_frames(container, input, &times, max_side).await,
        times.as_slice(),
    ) {
        (Ok(jpeg), [first, _, ..]) if jpeg.is_empty() => {
            grab_frames(container, input, &[*first], max_side).await
        }
        (Err(StageError::Permanent(_)), [first, _, ..]) => {
            grab_frames(container, input, &[*first], max_side).await
        }
        (result, _) => result,
    }
}

/// `count` frames spread over the video, `per_picture` of them side by side in
/// each JPEG: models charge by the picture, and a reel is narrow.
pub async fn extract_frames(
    input: &Path,
    info: &MediaInfo,
    count: u32,
    per_picture: usize,
    max_side: u32,
) -> Result<Vec<Vec<u8>>, StageError> {
    if count == 0 || !info.has_video {
        return Ok(Vec::new());
    }
    let container = sniff(input).await?;
    let max_side = max_side.clamp(16, 4096);
    let count = count.min(MAX_FRAMES);
    let work = async {
        let mut frames: Vec<Vec<u8>> = Vec::new();
        let mut failure = None;
        if !container.is_image() {
            let known = info.duration_secs.is_finite() && info.duration_secs > 0.0;
            let span = info.duration_secs.min(MAX_SPREAD_SECS);
            // Middle of each slice; one per second when the length is unknown.
            let times: Vec<f64> = (0..count)
                .map(|i| match known {
                    true => span * (f64::from(i) + 0.5) / f64::from(count),
                    false => f64::from(i),
                })
                .collect();
            let grabs: Vec<_> = times
                .chunks(if known { per_picture.max(1) } else { 1 })
                .map(|times| grab_some(container, input, times.to_vec(), max_side))
                .collect();
            let mut grabs = stream::iter(grabs).buffered(FRAMES_AT_ONCE);
            while let Some(grabbed) = grabs.next().await {
                match grabbed {
                    Ok(jpeg) if !jpeg.is_empty() => {
                        if frames.last() != Some(&jpeg) {
                            frames.push(jpeg);
                        }
                        continue;
                    }
                    Ok(_) => {}
                    Err(e @ StageError::Transient(_)) => return Err(e),
                    Err(e) => failure = Some(e),
                }
                if !known {
                    break;
                }
            }
        }
        // Images, and videos where no seek position produced a picture.
        if frames.is_empty() {
            match grab_frames(container, input, &[], max_side).await {
                Ok(jpeg) if !jpeg.is_empty() => frames.push(jpeg),
                Ok(_) => {}
                Err(e) => return Err(e),
            }
        }
        match (frames.is_empty(), failure) {
            (false, _) => Ok(frames),
            (true, Some(e)) => Err(e),
            (true, None) => Err(StageError::Permanent(anyhow!("no decodable video frame"))),
        }
    };
    tokio::time::timeout(FRAMES_TIMEOUT, work)
        .await
        .map_err(|_| StageError::Transient(anyhow!("frame extraction timed out")))?
}

/// 16 kHz mono PCM WAV of at most the first few minutes. Returns false if there is no audio.
pub async fn extract_audio(
    input: &Path,
    info: &MediaInfo,
    output_wav: &Path,
) -> Result<bool, StageError> {
    if !info.has_audio {
        return Ok(false);
    }
    if input == output_wav {
        return Err(StageError::Permanent(anyhow!(
            "audio output would overwrite the input"
        )));
    }
    let container = sniff(input).await?;
    let mut a = ffmpeg_base();
    a.extend(input_args(container, input));
    a.extend(args([
        "-map",
        "0:a:0",
        "-vn",
        "-sn",
        "-dn",
        "-ac",
        "1",
        "-ar",
        "16000",
        "-c:a",
        "pcm_s16le",
    ]));
    a.push("-t".into());
    a.push(MAX_AUDIO_SECS.to_string().into());
    a.extend(args([
        "-fs",
        "10000000",
        "-map_metadata",
        "-1",
        "-fflags",
        "+bitexact",
        "-f",
        "wav",
    ]));
    a.push(file_arg(output_wav));
    if let Err(e) = run("ffmpeg", a, 4096, AUDIO_TIMEOUT).await {
        let _ = tokio::fs::remove_file(output_wav).await;
        return Err(e);
    }
    let len = tokio::fs::metadata(output_wav)
        .await
        .map_err(StageError::transient)?
        .len();
    // A bare header means the stream held no samples.
    if len <= 44 {
        let _ = tokio::fs::remove_file(output_wav).await;
        return Ok(false);
    }
    Ok(true)
}

/// The same speech at a twentieth of the size, for sending it somewhere.
pub async fn compress_speech(wav: &Path) -> Result<Vec<u8>, StageError> {
    let mut a = ffmpeg_base();
    a.extend(args(["-f", "wav", "-i"]));
    a.push(file_arg(wav));
    a.extend(args([
        "-c:a", "libopus", "-b:a", "24k", "-f", "ogg", "pipe:1",
    ]));
    run("ffmpeg", a, MAX_SPEECH_BYTES, AUDIO_TIMEOUT).await
}

pub async fn compress_video(input: &Path, output: &Path, max_bytes: u64) -> Result<(), StageError> {
    if input == output {
        return Err(StageError::Permanent(anyhow!(
            "output would overwrite the input"
        )));
    }
    let info = probe(input).await?;
    let container = sniff(input).await?;
    if !info.has_video || container.is_image() {
        return Err(StageError::Permanent(anyhow!("input is not a video")));
    }
    if info.duration_secs > MAX_COMPRESS_SECS {
        return Err(StageError::Permanent(anyhow!(
            "video is too long to compress"
        )));
    }
    // With no duration, guess a typical reel; the size check below catches a bad guess.
    let secs = if info.duration_secs > 0.0 {
        info.duration_secs.max(1.0)
    } else {
        90.0
    };
    // Leave room for the container and for rate control overshoot.
    let total_bps = max_bytes as f64 * 8.0 * 0.90 / secs;
    let audio_bps = if info.has_audio {
        (total_bps * 0.15).clamp(24_000.0, 96_000.0)
    } else {
        0.0
    };
    let mut video_bps = (total_bps - audio_bps).min(4_000_000.0);

    for _ in 0..3 {
        if video_bps < 20_000.0 {
            break;
        }
        let side = match video_bps {
            b if b >= 1_500_000.0 => 1280,
            b if b >= 700_000.0 => 960,
            b if b >= 300_000.0 => 640,
            _ => 426,
        };
        let mut a = ffmpeg_base();
        a.extend(input_args(container, input));
        a.extend(args(["-map", "0:V:0"]));
        if info.has_audio {
            a.extend(args(["-map", "0:a:0", "-c:a", "aac", "-ac", "2", "-b:a"]));
            a.push(format!("{}", audio_bps as u64).into());
        }
        a.extend(args(["-sn", "-dn", "-t"]));
        a.push(format!("{MAX_COMPRESS_SECS}").into());
        a.push("-vf".into());
        a.push(
            format!(
                "scale=w='min(iw,{side})':h='min(ih,{side})':\
                 force_original_aspect_ratio=decrease:force_divisible_by=2,format=yuv420p"
            )
            .into(),
        );
        a.extend(args([
            "-c:v", "libx264", "-preset", "veryfast", "-threads", THREADS,
        ]));
        let rate = video_bps as u64;
        for (flag, value) in [("-b:v", rate), ("-maxrate", rate), ("-bufsize", rate * 2)] {
            a.push(flag.into());
            a.push(value.to_string().into());
        }
        a.extend(args([
            "-map_metadata",
            "-1",
            "-map_chapters",
            "-1",
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
        ]));
        a.push(file_arg(output));

        if let Err(e) = run("ffmpeg", a, 4096, COMPRESS_TIMEOUT).await {
            let _ = tokio::fs::remove_file(output).await;
            return Err(e);
        }
        let len = tokio::fs::metadata(output)
            .await
            .map_err(StageError::transient)?
            .len();
        if len > 0 && len <= max_bytes {
            return Ok(());
        }
        video_bps *= 0.65;
    }
    let _ = tokio::fs::remove_file(output).await;
    Err(StageError::Permanent(anyhow!(
        "cannot compress the video to {max_bytes} bytes"
    )))
}

pub async fn check_tools() -> anyhow::Result<()> {
    for tool in ["ffmpeg", "ffprobe"] {
        run(tool, args(["-version"]).collect(), 64 * 1024, PROBE_TIMEOUT).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn ffmpeg(args: &[&str], out: &Path) {
        let status = std::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-nostdin", "-v", "error", "-y"])
            .args(args)
            .arg(out)
            .status()
            .unwrap();
        assert!(status.success(), "could not generate {out:?}");
    }

    const VIDEO: [&str; 4] = [
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=640x360:rate=25:duration=4",
    ];
    const TONE: [&str; 4] = ["-f", "lavfi", "-i", "sine=frequency=440:duration=4"];

    fn clip(dir: &TempDir, name: &str, parts: &[&[&str]]) -> PathBuf {
        let path = dir.path().join(name);
        ffmpeg(&parts.concat(), &path);
        path
    }

    fn av_clip(dir: &TempDir, name: &str) -> PathBuf {
        clip(
            dir,
            name,
            &[&VIDEO, &TONE, &["-pix_fmt", "yuv420p", "-shortest"]],
        )
    }

    fn dims(jpeg: &[u8]) -> (u32, u32) {
        assert!(jpeg.starts_with(&[0xff, 0xd8, 0xff]));
        let mut i = 2;
        while i + 9 < jpeg.len() {
            assert_eq!(jpeg[i], 0xff);
            let marker = jpeg[i + 1];
            let be = |a: usize| u32::from(u16::from_be_bytes([jpeg[a], jpeg[a + 1]]));
            if (0xc0..=0xc2).contains(&marker) {
                return (be(i + 7), be(i + 5));
            }
            i += 2 + be(i + 2) as usize;
        }
        panic!("no frame header");
    }

    fn permanent<T: std::fmt::Debug>(r: Result<T, StageError>) {
        assert!(matches!(r, Err(StageError::Permanent(_))), "{r:?}");
    }

    #[tokio::test]
    async fn tools_are_present() {
        check_tools().await.unwrap();
    }

    #[tokio::test]
    async fn video_with_audio() {
        let dir = TempDir::new().unwrap();
        let path = av_clip(&dir, "a.mp4");
        let info = probe(&path).await.unwrap();
        assert!(info.has_video && info.has_audio);
        assert!((3.5..4.5).contains(&info.duration_secs), "{info:?}");

        let frames = extract_frames(&path, &info, 6, 1, 320).await.unwrap();
        assert_eq!(frames.len(), 6);
        assert!(frames.windows(2).all(|w| w[0] != w[1]));
        assert!(frames.iter().all(|f| dims(f) == (320, 180)));

        // Never upscaled.
        let frames = extract_frames(&path, &info, 1, 1, 4000).await.unwrap();
        assert_eq!(dims(&frames[0]), (640, 360));
        assert!(
            extract_frames(&path, &info, 0, 1, 320)
                .await
                .unwrap()
                .is_empty()
        );

        let wav = dir.path().join("a.wav");
        assert!(extract_audio(&path, &info, &wav).await.unwrap());
        let bytes = std::fs::read(&wav).unwrap();
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            16_000
        );
        assert!((100_000..150_000).contains(&bytes.len()), "{}", bytes.len());
    }

    #[tokio::test]
    async fn frames_sit_side_by_side() {
        let dir = tempfile::tempdir().unwrap();
        let path = av_clip(&dir, "a.mp4");
        let info = probe(&path).await.unwrap();
        let single = extract_frames(&path, &info, 1, 1, 320).await.unwrap();
        let (w, h) = dims(&single[0]);
        let pairs = extract_frames(&path, &info, 5, 2, 320).await.unwrap();
        let sizes: Vec<_> = pairs.iter().map(|p| dims(p)).collect();
        assert_eq!(sizes, [(w * 2, h), (w * 2, h), (w, h)]);
        // A header that claims far more than there is.
        let info = MediaInfo {
            duration_secs: info.duration_secs * 3.0,
            ..info
        };
        let some = extract_frames(&path, &info, 6, 2, 320).await.unwrap();
        assert!(!some.is_empty());
    }

    #[tokio::test]
    async fn other_containers() {
        let dir = TempDir::new().unwrap();
        for name in ["a.webm", "a.mkv", "a.avi"] {
            let path = av_clip(&dir, name);
            let info = probe(&path).await.unwrap();
            assert!(info.has_video && info.has_audio, "{name}");
            assert_eq!(
                extract_frames(&path, &info, 3, 1, 200).await.unwrap().len(),
                3,
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn no_audio() {
        let dir = TempDir::new().unwrap();
        let path = clip(&dir, "v.mp4", &[&VIDEO, &["-pix_fmt", "yuv420p"]]);
        let info = probe(&path).await.unwrap();
        assert!(info.has_video && !info.has_audio);
        let wav = dir.path().join("v.wav");
        assert!(!extract_audio(&path, &info, &wav).await.unwrap());
        assert!(!wav.exists());
    }

    #[tokio::test]
    async fn audio_only_and_cover_art() {
        let dir = TempDir::new().unwrap();
        let path = clip(&dir, "s.m4a", &[&TONE]);
        let info = probe(&path).await.unwrap();
        assert!(!info.has_video && info.has_audio);
        assert!(
            extract_frames(&path, &info, 5, 1, 320)
                .await
                .unwrap()
                .is_empty()
        );

        let art = clip(&dir, "art.png", &[&VIDEO, &["-frames:v", "1"]]);
        let art = art.to_str().unwrap().to_string();
        let covered = clip(
            &dir,
            "c.m4a",
            &[
                &TONE,
                &["-i", &art, "-map", "0:a", "-map", "1:v", "-c:v", "png"],
                &["-disposition:v", "attached_pic"],
            ],
        );
        assert!(!probe(&covered).await.unwrap().has_video);
    }

    #[tokio::test]
    async fn still_images() {
        let dir = TempDir::new().unwrap();
        for name in ["i.jpg", "i.png", "i.webp", "odd %03d *.jpg"] {
            let one = ["-frames:v", "1", "-update", "1"];
            let path = clip(&dir, name, &[&VIDEO, &one]);
            let info = probe(&path).await.unwrap();
            assert!(info.has_video && !info.has_audio, "{name}");
            assert_eq!(info.duration_secs, 0.0);
            let frames = extract_frames(&path, &info, 8, 1, 320).await.unwrap();
            assert_eq!(frames.len(), 1, "{name}");
            assert_eq!(dims(&frames[0]), (320, 180));
        }
    }

    #[tokio::test]
    async fn unknown_duration() {
        let dir = TempDir::new().unwrap();
        // Written to a pipe, webm carries no duration.
        let out = std::process::Command::new("ffmpeg")
            .args(["-v", "error"])
            .args(VIDEO)
            .args(["-f", "webm", "pipe:1"])
            .output()
            .unwrap();
        let path = dir.path().join("live.webm");
        std::fs::write(&path, out.stdout).unwrap();
        let info = probe(&path).await.unwrap();
        assert_eq!(info.duration_secs, 0.0);
        let frames = extract_frames(&path, &info, 10, 1, 160).await.unwrap();
        assert!((3..=5).contains(&frames.len()), "{}", frames.len());
    }

    #[tokio::test]
    async fn a_duration_that_is_too_long_still_yields_frames() {
        let dir = TempDir::new().unwrap();
        let path = av_clip(&dir, "a.mp4");
        let info = MediaInfo {
            duration_secs: 1e12,
            has_video: true,
            has_audio: true,
        };
        assert!(
            !extract_frames(&path, &info, 4, 1, 160)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn corrupt_and_foreign_files() {
        let dir = TempDir::new().unwrap();
        let write = |name: &str, data: &[u8]| {
            let p = dir.path().join(name);
            std::fs::write(&p, data).unwrap();
            p
        };
        permanent(probe(&write("empty.mp4", b"")).await);
        permanent(probe(&write("text.mp4", b"hello, not a video")).await);
        permanent(probe(&write("junk.mp4", b"\0\0\0\x18ftypisom garbage garbage")).await);
        permanent(probe(&write("junk.jpg", &[0xff, 0xd8, 0xff, 0, 1, 2, 3])).await);
        permanent(probe(&dir.path().join("missing.mp4")).await);
        permanent(probe(dir.path()).await);

        let info = MediaInfo {
            duration_secs: 3.0,
            has_video: true,
            has_audio: true,
        };
        let bad = write("bad.mp4", b"\0\0\0\x18ftypisom garbage garbage");
        permanent(extract_frames(&bad, &info, 3, 1, 100).await);
        permanent(extract_audio(&bad, &info, &dir.path().join("o.wav")).await);
        permanent(compress_video(&bad, &dir.path().join("o.mp4"), 1_000_000).await);
    }

    #[tokio::test]
    async fn playlists_disguised_as_video_are_refused() {
        let dir = TempDir::new().unwrap();
        let secret = av_clip(&dir, "secret.ts.mp4");
        let secret = secret.to_str().unwrap();
        let cases = [
            format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\n{secret}\n#EXT-X-ENDLIST\n"),
            format!("ffconcat version 1.0\nfile '{secret}'\n"),
            "#EXTM3U\n#EXTINF:4,\nhttp://127.0.0.1:1/x.ts\n#EXT-X-ENDLIST\n".to_string(),
        ];
        for (i, body) in cases.iter().enumerate() {
            let path = dir.path().join(format!("fake{i}.mp4"));
            std::fs::write(&path, body).unwrap();
            permanent(probe(&path).await);
            // Even if the magic check were fooled, the forced demuxer refuses it.
            let mut a = args(["-v", "error", "-show_streams"]).collect::<Vec<_>>();
            a.extend(input_args(Container::Mov, &path));
            permanent(run("ffprobe", a, 65536, PROBE_TIMEOUT).await);
        }
    }

    #[test]
    fn odd_paths_are_never_options_or_protocols() {
        for name in ["-x.mp4", "concat:a|b", "http://example.com/a.mp4"] {
            let a = input_args(Container::Mov, Path::new(name));
            assert_eq!(a.last().unwrap(), &OsString::from(format!("file:{name}")));
        }
    }

    #[tokio::test]
    async fn names_with_dashes_and_colons() {
        let dir = TempDir::new().unwrap();
        let path = av_clip(&dir, "a.mp4");
        let odd = dir.path().join("-i concat:x.mp4");
        std::fs::rename(path, &odd).unwrap();
        let info = probe(&odd).await.unwrap();
        assert_eq!(
            extract_frames(&odd, &info, 2, 1, 100).await.unwrap().len(),
            2
        );
    }

    #[tokio::test]
    async fn compresses_to_the_target() {
        let dir = TempDir::new().unwrap();
        let input = clip(
            &dir,
            "big.mp4",
            &[
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=1280x720:rate=30:duration=4",
                ],
                &TONE,
                &["-pix_fmt", "yuv420p", "-b:v", "6M", "-shortest"],
            ],
        );
        let before = std::fs::metadata(&input).unwrap().len();
        let target = 200_000;
        assert!(before > target);
        let output = dir.path().join("small.mp4");
        compress_video(&input, &output, target).await.unwrap();
        assert!(std::fs::metadata(&output).unwrap().len() <= target);
        let info = probe(&output).await.unwrap();
        assert!(info.has_video && info.has_audio && info.duration_secs > 3.5);

        let none = dir.path().join("none.mp4");
        permanent(compress_video(&input, &none, 2_000).await);
        assert!(!none.exists());
        permanent(compress_video(&input, &input, target).await);
        assert_eq!(std::fs::metadata(&input).unwrap().len(), before);
    }

    #[tokio::test]
    async fn tools_are_bounded() {
        let slow = run(
            "sleep",
            args(["20"]).collect(),
            10,
            Duration::from_millis(200),
        )
        .await;
        assert!(matches!(slow, Err(StageError::Transient(_))));
        permanent(run("yes", Vec::new(), 1000, Duration::from_secs(10)).await);
        let missing = run("no-such-tool-here", Vec::new(), 10, Duration::from_secs(1)).await;
        assert!(matches!(missing, Err(StageError::Transient(_))));
    }

    #[tokio::test]
    async fn tools_are_not_given_the_environment() {
        let out = run("env", Vec::new(), 64 * 1024, PROBE_TIMEOUT)
            .await
            .unwrap();
        let out = String::from_utf8(out).unwrap();
        // The test runner sets plenty of variables; only PATH may get through.
        let names: Vec<&str> = out
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, ["PATH"]);
    }
}
