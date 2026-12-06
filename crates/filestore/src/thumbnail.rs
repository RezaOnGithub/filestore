//! The `thumbnail` extractor (DESIGN.md §4.2 "Thumbnails", Q18): a seeking
//! extractor that runs only when a Verify request names it. Which tool it
//! runs depends on the format `sniff` found in the same read:
//!
//! * an image is scaled by ImageMagick (`magick`);
//! * a PDF gives its first page through `pdftoppm`;
//! * a media file gives its embedded cover image when it has one and
//!   otherwise, if it has video, a frame grab, both through `ffmpeg` after
//!   `ffprobe` has listed its streams. Audio without a cover gives a result
//!   without an artifact: there is nothing to show.
//!
//! Every tool reads the file as `/dev/fd/3` (`tool.rs`). The output is a PNG
//! no larger than the configured size on either side, without timestamps or
//! other metadata, so that a re-run reproduces it byte for byte.

use std::cell::RefCell;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::extract::{ArtifactOut, SeekError, SeekOutput, SeekingExtractor, Settings};
use crate::tool::{self, ToolError};

pub const NAME: &str = "thumbnail";
/// The extractor's own version. Its identity's version adds the versions
/// of the tools it runs.
const VERSION: &str = "1";
pub const DEFAULT_SIZE: u64 = 256;
const SIZES: std::ops::RangeInclusive<u64> = 16..=1024;
/// Standard output of a tool beyond this is a failure.
const MAX_PNG: usize = 16 << 20;

/// The canonical configuration: `{"size": N}`, the longest side in pixels.
pub fn canonical(v: &Value) -> Result<String, String> {
    let m = v.as_object().ok_or("its settings must be a JSON object")?;
    if let Some(k) = m.keys().find(|k| *k != "size") {
        return Err(format!("unknown setting {k:?}; the only one is \"size\""));
    }
    let size = match m.get("size") {
        None => DEFAULT_SIZE,
        Some(s) => s
            .as_u64()
            .filter(|s| SIZES.contains(s))
            .ok_or_else(|| format!("size must be an integer from {} to {}", SIZES.start(), SIZES.end()))?,
    };
    Ok(json!({"size": size}).to_string())
}

/// The canonical configuration a request without settings gets, which
/// views prefer.
pub fn default_config() -> String {
    canonical(&json!({})).expect("the default settings are valid")
}

/// The tool that makes a thumbnail of a format `sniff` reports.
enum Source {
    /// ImageMagick, with the coder that reads this format.
    Image(&'static str),
    Pdf,
    Media,
}

fn source(format: &str) -> Option<Source> {
    Some(match format {
        "png" => Source::Image("png"),
        "jpeg" => Source::Image("jpeg"),
        "gif" => Source::Image("gif"),
        "webp" => Source::Image("webp"),
        "tiff" => Source::Image("tiff"),
        "bmp" => Source::Image("bmp"),
        "psd" => Source::Image("psd"),
        "heif" => Source::Image("heic"),
        "avif" => Source::Image("avif"),
        "pdf" => Source::Pdf,
        "mp3" | "mpeg-audio" | "aac" | "flac" | "ogg" | "wav" | "aiff" | "m4a" | "mp4" | "quicktime" | "3gp"
        | "matroska" | "webm" | "avi" | "flv" | "asf" | "mpeg-ts" | "mpeg" => Source::Media,
        _ => return None,
    })
}

fn sniffed<'a>(streamed: &[(&str, &'a Value)]) -> Option<&'a str> {
    streamed.iter().find(|(name, _)| *name == "sniff").and_then(|(_, v)| v["format"].as_str())
}

/// Whether the extractor runs for content of `size` bytes whose format
/// `sniff` gave as `format`. The backfill advisor asks the same question.
pub fn applies(size: u64, format: Option<&str>) -> bool {
    size > 0 && format.and_then(source).is_some()
}

pub struct Thumbnail {
    size: u64,
    config: String,
    version: String,
    settings: Settings,
}

/// Make the extractor for a canonical configuration. Asks each tool for its
/// version, which becomes part of the extractor's identity: another build
/// of a tool may scale or encode differently.
pub fn make(config: &str, settings: &Settings) -> Box<dyn SeekingExtractor> {
    let size = serde_json::from_str::<Value>(config).ok().and_then(|v| v["size"].as_u64()).unwrap_or(DEFAULT_SIZE);
    Box::new(Thumbnail {
        size,
        config: config.to_string(),
        version: version(settings),
        settings: settings.clone(),
    })
}

/// The version part of the extractor's identity on this host now: its own
/// version and what each tool reports.
pub fn version(settings: &Settings) -> String {
    format!(
        "{VERSION};magick={};pdftoppm={};ffmpeg={};ffprobe={}",
        tool_version(&settings.magick, "-version", settings),
        tool_version(&settings.pdftoppm, "-v", settings),
        tool_version(&settings.ffmpeg, "-version", settings),
        tool_version(&settings.ffprobe, "-version", settings),
    )
}

/// How long `current_version` reuses what the tools reported.
pub const VERSION_REUSE: Duration = Duration::from_secs(60);

/// `version` as last asked, with the tools it was asked of.
pub struct KnownVersion {
    tools: [PathBuf; 4],
    asked_at: Instant,
    version: String,
}

/// `version`, reusing the answer kept in `known` for `VERSION_REUSE` if the
/// tools are the same programs. Asking every tool takes a few hundred
/// milliseconds, and the backfill advisor (`advise.rs`) wants the version
/// whenever the suggestions are computed; a tool installed or upgraded
/// meanwhile is noticed within the minute.
pub fn current_version(settings: &Settings, known: &RefCell<Option<KnownVersion>>) -> String {
    let tools = [settings.magick.clone(), settings.pdftoppm.clone(), settings.ffmpeg.clone(), settings.ffprobe.clone()];
    if let Some(k) = known.borrow().as_ref()
        && k.tools == tools
        && k.asked_at.elapsed() < VERSION_REUSE
    {
        return k.version.clone();
    }
    let version = version(settings);
    *known.borrow_mut() = Some(KnownVersion {
        tools,
        asked_at: Instant::now(),
        version: version.clone(),
    });
    version
}

/// A tool's version from what it prints when asked: `missing` when it is
/// not installed, `unknown` when it cannot say.
fn tool_version(program: &Path, arg: &str, settings: &Settings) -> String {
    let mut cmd = Command::new(program);
    cmd.arg(arg);
    match tool::run(cmd, None, &settings.limits(Instant::now() + settings.deadline, 1 << 16)) {
        Err(ToolError::Missing) => "missing".into(),
        Err(_) => "unknown".into(),
        // pdftoppm prints its version on standard error.
        Ok(f) => parse_version(&String::from_utf8_lossy(&f.stdout))
            .or_else(|| parse_version(&f.stderr))
            .unwrap_or_else(|| "unknown".into()),
    }
}

/// `Version: ImageMagick 7.1.1-43 Q16 x86_64 22550 https://…` gives
/// `7.1.1-43 Q16 x86_64 22550`; `ffmpeg version 7.1.6-0+deb13u1 Copyright …`
/// and `pdftoppm version 25.03.0` give the word after `version`.
fn parse_version(text: &str) -> Option<String> {
    let line = text.lines().find(|l| !l.trim().is_empty())?;
    let words: Vec<&str> = line.split_whitespace().collect();
    if let Some(i) = words.iter().position(|w| *w == "ImageMagick") {
        let v: Vec<&str> = words[i + 1..].iter().take_while(|w| !w.starts_with("http")).copied().collect();
        return (!v.is_empty()).then(|| v.join(" "));
    }
    if let Some(i) = words.iter().position(|w| *w == "version") {
        return words.get(i + 1).map(|w| w.to_string());
    }
    Some(line.trim().chars().take(80).collect())
}

impl SeekingExtractor for Thumbnail {
    fn name(&self) -> &'static str {
        NAME
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn config(&self) -> &str {
        &self.config
    }

    fn applies(&self, size: u64, streamed: &[(&str, &Value)]) -> bool {
        applies(size, sniffed(streamed))
    }

    fn run(&self, file: &File, streamed: &[(&str, &Value)], deadline: Instant) -> Result<SeekOutput, SeekError> {
        let s = self.size;
        let source = sniffed(streamed).and_then(source).ok_or(SeekError::Failed("no format to work from".into()))?;
        match source {
            Source::Image(coder) => {
                let mut cmd = Command::new(&self.settings.magick);
                if coder == "jpeg" {
                    // Let the JPEG decoder scale down while it decodes.
                    cmd.args(["-define", &format!("jpeg:size={}x{}", 2 * s, 2 * s)]);
                }
                cmd.arg(format!("{coder}:/dev/fd/3[0]")).args([
                    "-auto-orient",
                    "-thumbnail",
                    &format!("{s}x{s}>"),
                    // No orientation chunk, timestamps, or profiles.
                    "-orient",
                    "undefined",
                    "-strip",
                    "-define",
                    "png:exclude-chunks=date,time",
                    "png:-",
                ]);
                self.png(cmd, "magick", file, deadline, "image")
            }
            Source::Pdf => {
                let mut cmd = Command::new(&self.settings.pdftoppm);
                // Without an output prefix, pdftoppm writes to standard output.
                cmd.args(["-png", "-singlefile", "-f", "1", "-scale-to", &s.to_string(), "/dev/fd/3"]);
                self.png(cmd, "pdftoppm", file, deadline, "page")
            }
            Source::Media => self.media(file, deadline),
        }
    }
}

impl Thumbnail {
    /// The cover image of a media file, or else a frame of its first video
    /// stream, or else nothing.
    fn media(&self, file: &File, deadline: Instant) -> Result<SeekOutput, SeekError> {
        let mut probe = Command::new(&self.settings.ffprobe);
        probe.args([
            "-v",
            "error",
            "-show_entries",
            "stream=index,codec_type:stream_disposition=attached_pic",
            "-of",
            "json",
            "/dev/fd/3",
        ]);
        let listed = finish(tool::run(probe, Some(file), &self.settings.limits(deadline, 1 << 20)), "ffprobe")?;
        let streams: Value = serde_json::from_slice(&listed)
            .map_err(|e| SeekError::Failed(format!("ffprobe printed no stream list: {e}")))?;
        let streams = streams["streams"].as_array().cloned().unwrap_or_default();
        let video = |cover: bool| {
            streams.iter().find(|st| {
                st["codec_type"] == "video" && (st["disposition"]["attached_pic"].as_i64() == Some(1)) == cover
            })
        };
        let (stream, source) = match (video(true), video(false)) {
            (Some(st), _) => (st, "cover"),
            (None, Some(st)) => (st, "frame"),
            (None, None) => {
                return Ok(SeekOutput {
                    payload: json!({"source": "none", "reason": "no embedded cover image and no video stream"}),
                    artifact: None,
                });
            }
        };
        let index = stream["index"].as_u64().ok_or(SeekError::Failed("ffprobe gave a stream no index".into()))?;
        let s = self.size;
        // Shrink only, keeping the aspect ratio, with exact arithmetic.
        let scale = format!(
            "scale=w='min({s},iw)':h='min({s},ih)':force_original_aspect_ratio=decrease:flags=bicubic+accurate_rnd+full_chroma_int+bitexact"
        );
        // The `thumbnail` filter picks a representative frame of the first
        // hundred, which avoids most black opening frames.
        let filter = if source == "frame" { format!("thumbnail,{scale}") } else { scale };
        let mut cmd = Command::new(&self.settings.ffmpeg);
        cmd.args(["-nostdin", "-v", "error", "-i", "/dev/fd/3", "-map", &format!("0:{index}"), "-vf", &filter])
            .args(["-frames:v", "1", "-map_metadata", "-1", "-fflags", "+bitexact", "-flags:v", "+bitexact"])
            .args(["-f", "image2pipe", "-c:v", "png", "-"]);
        self.png(cmd, "ffmpeg", file, deadline, source)
    }

    /// Run a tool that writes one PNG to standard output, and check it.
    fn png(&self, cmd: Command, tool: &str, file: &File, deadline: Instant, source: &str) -> Result<SeekOutput, SeekError> {
        let bytes = finish(tool::run(cmd, Some(file), &self.settings.limits(deadline, MAX_PNG)), tool)?;
        let Some((width, height)) = png_size(&bytes) else {
            return Err(SeekError::Failed(format!("{tool} did not write a PNG")));
        };
        if width > self.size || height > self.size {
            return Err(SeekError::Failed(format!("{tool} made a {width}×{height} image, larger than {}", self.size)));
        }
        Ok(SeekOutput {
            payload: json!({"source": source, "width": width, "height": height}),
            artifact: Some(ArtifactOut {
                media_type: "image/png",
                extension: "png",
                bytes,
            }),
        })
    }
}

/// Standard output of a tool that exited successfully.
fn finish(r: Result<tool::Finished, ToolError>, tool: &str) -> Result<Vec<u8>, SeekError> {
    match r {
        Ok(f) if f.status.success() => Ok(f.stdout),
        Ok(f) => Err(SeekError::Failed(format!("{tool} failed: {}", f.failure()))),
        Err(ToolError::Missing) => Err(SeekError::Missing(tool.to_string())),
        Err(ToolError::Timeout) => Err(SeekError::Timeout(tool.to_string())),
        Err(ToolError::Failed(m)) => Err(SeekError::Failed(format!("{tool}: {m}"))),
    }
}

/// Width and height of a PNG with a nonempty image.
fn png_size(b: &[u8]) -> Option<(u64, u64)> {
    if b.len() < 24 || !b.starts_with(b"\x89PNG\r\n\x1a\n") || &b[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(b[16..20].try_into().unwrap());
    let h = u32::from_be_bytes(b[20..24].try_into().unwrap());
    (w > 0 && h > 0).then_some((u64::from(w), u64::from(h)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configurations_are_canonical() {
        assert_eq!(canonical(&json!({})).unwrap(), r#"{"size":256}"#);
        assert_eq!(canonical(&json!({"size": 256})).unwrap(), r#"{"size":256}"#);
        assert_eq!(canonical(&json!({"size": 64})).unwrap(), r#"{"size":64}"#);
        for bad in [json!(null), json!("x"), json!({"size": 0}), json!({"size": 4096}), json!({"size": 1.5}), json!({"width": 9})] {
            assert!(canonical(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn versions_from_what_tools_print() {
        let v = |s: &str| parse_version(s).unwrap();
        assert_eq!(v("Version: ImageMagick 7.1.1-43 Q16 x86_64 22550 https://imagemagick.org\nCopyright: …"), "7.1.1-43 Q16 x86_64 22550");
        assert_eq!(v("ffmpeg version 7.1.6-0+deb13u1 Copyright (c) 2000-2026 the FFmpeg developers"), "7.1.6-0+deb13u1");
        assert_eq!(v("pdftoppm version 25.03.0\nCopyright 2005-2025"), "25.03.0");
        assert_eq!(v("\nsomething else\n"), "something else");
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn formats_choose_the_tool() {
        assert!(matches!(source("jpeg"), Some(Source::Image("jpeg"))));
        assert!(matches!(source("heif"), Some(Source::Image("heic"))));
        assert!(matches!(source("pdf"), Some(Source::Pdf)));
        assert!(matches!(source("mp3"), Some(Source::Media)));
        assert!(matches!(source("mp4"), Some(Source::Media)));
        for none in ["text", "svg", "zip", "iso-bmff", "riff", "binary", "empty"] {
            assert!(source(none).is_none(), "{none}");
        }
    }
}
