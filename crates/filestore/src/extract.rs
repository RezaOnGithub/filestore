//! Extractors: programs that compute derived metadata from a verified Blob's
//! bytes alone. The registry lists them. `sniff`, a streaming extractor
//! that detects the file format from its leading bytes, runs on every full
//! read. `thumbnail` (`thumbnail.rs`), a seeking extractor, runs only when a
//! Verify request names it.
//!
//! The two kinds attach to a full read at the two points of DESIGN.md §3.4:
//! a streaming extractor is fed the bytes as they are hashed; a seeking
//! extractor runs afterwards on the same open handle, before the final
//! handle comparison, so that comparison covers its time.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Error, Result, thumbnail, tool};

pub trait StreamExtractor {
    fn name(&self) -> &'static str;
    fn version(&self) -> &'static str;
    /// Canonical encoding of every setting that affects the output.
    fn config(&self) -> String;
    fn feed(&mut self, data: &[u8]);
    fn finish(&mut self) -> Option<Value>;
}

/// What a seeking extractor found: a small JSON payload and, for a large
/// output, an artifact file (`artifacts.rs`).
pub struct SeekOutput {
    pub payload: Value,
    pub artifact: Option<ArtifactOut>,
}

pub struct ArtifactOut {
    pub media_type: &'static str,
    pub extension: &'static str,
    pub bytes: Vec<u8>,
}

/// Why a seeking extractor produced nothing. Each is a diagnostic; none
/// changes the content result.
#[derive(Debug)]
pub enum SeekError {
    /// The named program is not installed.
    Missing(String),
    /// The named program did not finish by the deadline and was killed.
    Timeout(String),
    /// The scan was cancelled while the named program ran, and it was
    /// stopped. Nothing failed.
    Cancelled(String),
    Failed(String),
}

pub trait SeekingExtractor {
    fn name(&self) -> &'static str;
    /// Includes what identifies the behaviour of the external programs it
    /// runs.
    fn version(&self) -> &str;
    /// Canonical encoding of every setting that affects the output.
    fn config(&self) -> &str;
    /// Whether there is anything to do for this content, decided from the
    /// outputs of the streaming extractors of the same read (`sniff`).
    fn applies(&self, size: u64, streamed: &[(&str, &Value)]) -> bool;
    /// Run against the open, fully read handle, by `deadline`, and stop
    /// when `cancelled` says the scan was cancelled (`tool::Limits`). Must
    /// not modify anything.
    fn run(
        &self,
        file: &File,
        streamed: &[(&str, &Value)],
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<SeekOutput, SeekError>;
}

/// How seeking extractors run on this host. A scan takes them from the
/// catalog (`Catalog::extraction`); tests substitute scripts for the tools.
#[derive(Clone, Debug)]
pub struct Settings {
    /// Programs the thumbnail extractor runs, looked up in `PATH` unless
    /// given as paths.
    pub magick: PathBuf,
    pub pdftoppm: PathBuf,
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    /// One run of a seeking extractor, every program it starts included,
    /// must finish within this time; it is stopped at the deadline.
    pub deadline: Duration,
    /// Time a program stopped at the deadline has between `SIGTERM` and
    /// `SIGKILL`, to remove its temporary files.
    pub grace: Duration,
    /// Each program run gets a directory of its own in this one, as its
    /// working and temporary directory (`tool.rs`).
    pub scratch: PathBuf,
    /// The most bytes a built-in manifest rendering (`json`, `jsonl`)
    /// buffers, and a converter may print; more gives no manifest.
    pub manifest_limit: usize,
    /// `uv`, which runs converters (`converter.rs`), looked up in `PATH`
    /// unless given as a path.
    pub uv: PathBuf,
    /// A converter's run, `uv` installing its dependencies included, must
    /// finish within this time; it is stopped at the deadline.
    pub converter_deadline: Duration,
    /// Skip a seeking extractor whose result for the Blob and identity
    /// exists (§4.2). Only tests turn this off: conflict detection, which
    /// keeps the first result when a re-run differs, is otherwise never
    /// reached for a seeking extractor.
    pub skip_existing: bool,
}

/// The default deadline of a seeking extractor's run.
pub const DEADLINE: Duration = Duration::from_secs(30);
/// The default deadline of a converter's run, which covers `uv` installing
/// the script's dependencies on first use.
pub const CONVERTER_DEADLINE: Duration = Duration::from_secs(120);
/// The default time between `SIGTERM` and `SIGKILL` at the deadline.
pub const GRACE: Duration = Duration::from_secs(1);
/// The directory under the catalog that holds the scratch directories of
/// programs while they run; opening the catalog empties it.
pub const SCRATCH_DIR: &str = "tmp";

impl Settings {
    /// The defaults, for a catalog in `catalog_dir`.
    pub fn new(catalog_dir: &Path) -> Settings {
        Settings {
            magick: "magick".into(),
            pdftoppm: "pdftoppm".into(),
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
            deadline: DEADLINE,
            grace: GRACE,
            scratch: catalog_dir.join(SCRATCH_DIR),
            manifest_limit: crate::manifest::DEFAULT_LIMIT,
            uv: "uv".into(),
            converter_deadline: CONVERTER_DEADLINE,
            skip_existing: true,
        }
    }

    /// Limits for one program run that must end by `deadline`, and stops
    /// when `cancelled` says so.
    pub fn limits<'a>(&'a self, deadline: Instant, max_output: usize, cancelled: &'a dyn Fn() -> bool) -> tool::Limits<'a> {
        tool::Limits {
            scratch: &self.scratch,
            deadline,
            grace: self.grace,
            max_output,
            cancelled,
        }
    }
}

/// Makes a streaming extractor for a canonical configuration.
pub type MakeStream = fn(&str) -> Box<dyn StreamExtractor>;
/// Makes a seeking extractor for a canonical configuration; programs it
/// runs meanwhile stop when the function says the scan was cancelled.
pub type MakeSeek = fn(&str, &Settings, &dyn Fn() -> bool) -> Box<dyn SeekingExtractor>;

/// How the scanner makes an extractor.
#[derive(Clone, Copy)]
pub enum Make {
    /// A fresh instance for each full read.
    Stream(MakeStream),
    /// One instance for the whole scan.
    Seek(MakeSeek),
}

pub struct Registered {
    pub name: &'static str,
    /// Runs on every full read. Otherwise the extractor runs only during
    /// the full reads of a Verify request that names it (DESIGN.md §4.2).
    pub default: bool,
    /// Validate requested settings (a JSON object) and return their
    /// canonical encoding, which is part of the extractor's identity.
    pub canonical: fn(&Value) -> std::result::Result<String, String>,
    pub make: Make,
}

static REGISTRY: &[Registered] = &[
    Registered {
        name: "sniff",
        default: true,
        canonical: no_settings,
        make: Make::Stream(make_sniff),
    },
    Registered {
        name: thumbnail::NAME,
        default: false,
        canonical: thumbnail::canonical,
        make: Make::Seek(thumbnail::make),
    },
];

/// Every extractor this build knows, by name.
pub fn registry() -> &'static [Registered] {
    REGISTRY
}

pub fn lookup(name: &str) -> Option<&'static Registered> {
    REGISTRY.iter().find(|e| e.name == name)
}

/// An extractor that a Verify request names, with its settings.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ExtractorRequest {
    pub name: String,
    /// A JSON object; absent means the extractor's defaults.
    #[serde(default = "empty_object")]
    pub config: Value,
}

fn empty_object() -> Value {
    json!({})
}

/// A requested extractor with its canonical configuration, as a scan
/// request stores it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Selected {
    pub name: String,
    pub config: String,
}

/// Validate a request's extractor selection: known, request-only extractors,
/// each named once, with valid settings.
pub fn select(requests: &[ExtractorRequest]) -> Result<Vec<Selected>> {
    let mut selected: Vec<Selected> = Vec::new();
    for r in requests {
        let Some(e) = lookup(&r.name) else {
            let names: Vec<&str> = REGISTRY.iter().filter(|e| !e.default).map(|e| e.name).collect();
            let offer = if names.is_empty() {
                "none can be requested".to_string()
            } else {
                format!("request one of: {}", names.join(", "))
            };
            return Err(Error::Invalid(format!("unknown extractor {:?}; {offer}", r.name)));
        };
        if e.default {
            return Err(Error::Invalid(format!(
                "extractor {} runs on every full read; a request does not name it",
                e.name
            )));
        }
        if selected.iter().any(|s| s.name == e.name) {
            return Err(Error::Invalid(format!("extractor {} is named twice", e.name)));
        }
        let config = (e.canonical)(&r.config).map_err(|m| Error::Invalid(format!("extractor {}: {m}", e.name)))?;
        selected.push(Selected {
            name: e.name.to_string(),
            config,
        });
    }
    Ok(selected)
}

/// The canonical configuration of an extractor that has no settings.
fn no_settings(v: &Value) -> std::result::Result<String, String> {
    match v.as_object() {
        Some(m) if m.is_empty() => Ok("{}".into()),
        Some(_) => Err("it takes no settings".into()),
        None => Err("its settings must be a JSON object".into()),
    }
}

fn make_sniff(_config: &str) -> Box<dyn StreamExtractor> {
    Box::new(Sniff::default())
}

const HEAD: usize = 8192;

#[derive(Default)]
pub struct Sniff {
    head: Vec<u8>,
    total: u64,
}

impl StreamExtractor for Sniff {
    fn name(&self) -> &'static str {
        "sniff"
    }

    fn version(&self) -> &'static str {
        // 2: common image, audio, and video containers.
        "2"
    }

    fn config(&self) -> String {
        "{}".into()
    }

    fn feed(&mut self, data: &[u8]) {
        if self.head.len() < HEAD {
            let take = (HEAD - self.head.len()).min(data.len());
            self.head.extend_from_slice(&data[..take]);
        }
        self.total += data.len() as u64;
    }

    fn finish(&mut self) -> Option<Value> {
        Some(sniff(&self.head, self.total))
    }
}

fn sniff(h: &[u8], total: u64) -> Value {
    let starts = |p: &[u8]| h.starts_with(p);
    if total == 0 {
        return json!({"format": "empty"});
    }
    if starts(b"%PDF-") {
        let version: String = h[5..h.len().min(12)]
            .iter()
            .take_while(|b| b.is_ascii_digit() || **b == b'.')
            .map(|&b| b as char)
            .collect();
        return json!({"format": "pdf", "version": version});
    }
    if starts(b"\x89PNG\r\n\x1a\n") && h.len() >= 24 {
        let w = u32::from_be_bytes(h[16..20].try_into().unwrap());
        let hgt = u32::from_be_bytes(h[20..24].try_into().unwrap());
        return json!({"format": "png", "width": w, "height": hgt});
    }
    if (starts(b"GIF87a") || starts(b"GIF89a")) && h.len() >= 10 {
        let w = u16::from_le_bytes([h[6], h[7]]);
        let hgt = u16::from_le_bytes([h[8], h[9]]);
        return json!({"format": "gif", "width": w, "height": hgt});
    }
    if starts(b"\xFF\xD8\xFF") {
        return json!({"format": "jpeg"});
    }
    if let Some(format) = sniff_media(h) {
        return format;
    }
    if starts(b"PK\x03\x04") {
        let find = |needle: &[u8]| h.windows(needle.len()).any(|w| w == needle);
        let kind = if find(b"word/") {
            "docx"
        } else if find(b"ppt/") {
            "pptx"
        } else if find(b"xl/") {
            "xlsx"
        } else if find(b"mimetypeapplication/vnd.oasis.opendocument") {
            "opendocument"
        } else if find(b"mimetypeapplication/epub+zip") {
            "epub"
        } else if find(b"[Content_Types].xml") {
            "ooxml"
        } else {
            "zip"
        };
        return json!({"format": kind});
    }
    if starts(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1") {
        return json!({"format": "ole2", "detail": "legacy Office (doc/xls/ppt) or other compound file"});
    }
    for (magic, format) in [
        (b"\x1F\x8B".as_slice(), "gzip"),
        (b"7z\xBC\xAF\x27\x1C", "7z"),
        (b"Rar!\x1A\x07", "rar"),
        (b"\x7FELF", "elf"),
        (b"MZ", "pe"),
        (b"{\\rtf", "rtf"),
        (b"%!PS", "postscript"),
        (b"RIFF", "riff"),
        (b"\x28\xB5\x2F\xFD", "zstd"),
        (b"\xFD7zXZ\x00", "xz"),
        (b"BZh", "bzip2"),
    ] {
        if starts(magic) {
            return json!({"format": format});
        }
    }
    let text = h.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(h);
    if is_text(text) {
        let lead: String = String::from_utf8_lossy(&text[..text.len().min(256)])
            .trim_start()
            .chars()
            .take(64)
            .collect::<String>()
            .to_ascii_lowercase();
        let format = if lead.starts_with("<!doctype html") || lead.starts_with("<html") {
            "html"
        } else if lead.starts_with("<?xml") {
            if lead.contains("<svg") { "svg" } else { "xml" }
        } else if lead.starts_with('{') || lead.starts_with('[') {
            "json-like text"
        } else {
            "text"
        };
        return json!({"format": format});
    }
    json!({"format": "binary"})
}

/// Image, audio, and video formats beyond the classic image signatures
/// above. The format names are what the thumbnail extractor dispatches on.
fn sniff_media(h: &[u8]) -> Option<Value> {
    let starts = |p: &[u8]| h.starts_with(p);
    let at = |i: usize, p: &[u8]| h.get(i..i + p.len()) == Some(p);
    let format = |f: &str| Some(json!({"format": f}));
    if starts(b"RIFF") {
        for (kind, f) in [(b"WEBP", "webp"), (b"WAVE", "wav"), (b"AVI ", "avi")] {
            if at(8, kind) {
                return format(f);
            }
        }
    }
    if starts(b"II*\x00") || starts(b"MM\x00*") {
        return format("tiff");
    }
    // "BM" alone is too weak: also require zero reserved bytes and a known
    // DIB header size.
    if starts(b"BM") && h.len() >= 18 && h[6..10] == [0, 0, 0, 0] {
        let dib = u32::from_le_bytes(h[14..18].try_into().unwrap());
        if [12, 40, 52, 56, 64, 108, 124].contains(&dib) {
            return format("bmp");
        }
    }
    if starts(b"8BPS\x00\x01") || starts(b"8BPS\x00\x02") {
        return format("psd");
    }
    if starts(b"FORM") && (at(8, b"AIFF") || at(8, b"AIFC")) {
        return format("aiff");
    }
    if starts(b"fLaC") {
        return format("flac");
    }
    if starts(b"OggS") {
        return format("ogg");
    }
    if starts(b"ID3") && h.len() >= 5 && (2..=4).contains(&h[3]) && h[4] != 0xFF {
        return format("mp3");
    }
    if starts(b"\x1A\x45\xDF\xA3") {
        // EBML: the DocType says which Matroska profile.
        let find = |needle: &[u8]| h.windows(needle.len()).any(|w| w == needle);
        return if find(b"webm") {
            format("webm")
        } else if find(b"matroska") {
            format("matroska")
        } else {
            format("ebml")
        };
    }
    if starts(b"\x30\x26\xB2\x75\x8E\x66\xCF\x11\xA6\xD9\x00\xAA\x00\x62\xCE\x6C") {
        return format("asf");
    }
    if starts(b"FLV\x01") {
        return format("flv");
    }
    // MPEG transport stream: a sync byte at the start of every 188-byte
    // packet in the head, at least four of them.
    // M2TS (AVCHD) puts a 4-byte timestamp before each packet.
    let ts = |packets: &[u8], size: usize| packets.len() >= 4 * size && packets.chunks_exact(size).all(|p| p[0] == 0x47);
    if ts(h, 188) || (h.len() > 4 && ts(&h[4..], 192)) {
        return format("mpeg-ts");
    }
    if starts(b"\x00\x00\x01\xBA") || starts(b"\x00\x00\x01\xB3") {
        return format("mpeg");
    }
    // An MPEG audio frame header without an ID3 tag in front, or AAC in
    // ADTS. `FF FE` and `FF FF` would be Layer I, which is rare, while
    // `FF FE` is also the byte-order mark of UTF-16 text.
    if h.len() >= 4 && h[0] == 0xFF && h[1] < 0xFE {
        let (version, layer) = ((h[1] >> 3) & 3, (h[1] >> 1) & 3);
        if h[1] & 0xF6 == 0xF0 && (h[2] >> 2) & 0xF < 13 {
            return format("aac");
        }
        let (bitrate, rate) = (h[2] >> 4, (h[2] >> 2) & 3);
        if h[1] & 0xE0 == 0xE0 && version != 1 && layer != 0 && bitrate != 15 && rate != 3 {
            return format(if layer == 1 { "mp3" } else { "mpeg-audio" });
        }
    }
    if h.len() >= 12 && &h[4..8] == b"ftyp" {
        return Some(iso_bmff(h));
    }
    if h.len() >= 8 && h[0] == 0 && [b"moov", b"mdat", b"wide", b"pnot"].iter().any(|a| &h[4..8] == *a) {
        // QuickTime files from before `ftyp` existed start with an atom;
        // the zero byte of its size keeps text such as "the wide sea" out.
        return format("quicktime");
    }
    None
}

/// An ISO base media file: an image when a compatible brand says so,
/// otherwise classified by its major brand. Unknown brands (camera raw
/// formats, for example) stay `iso-bmff`.
fn iso_bmff(h: &[u8]) -> Value {
    let size = u32::from_be_bytes(h[0..4].try_into().unwrap()) as usize;
    let end = size.min(h.len());
    let major: &[u8; 4] = h[8..12].try_into().unwrap();
    let mut brands = vec![major];
    if end > 16 {
        brands.extend(h[16..end].as_chunks::<4>().0);
    }
    let any = |set: &[&[u8; 4]]| brands.iter().any(|b| set.contains(b));
    let is = |set: &[&[u8; 4]]| set.contains(&major);
    let format = if any(&[b"avif", b"avis"]) {
        "avif"
    } else if any(&[b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"mif1", b"msf1"]) {
        "heif"
    } else if is(&[b"qt  "]) {
        "quicktime"
    } else if is(&[b"M4A ", b"M4B ", b"M4P "]) {
        "m4a"
    } else if major.starts_with(b"3g") {
        "3gp"
    } else if is(&[
        b"isom", b"iso2", b"iso3", b"iso4", b"iso5", b"iso6", b"mp41", b"mp42", b"mp71", b"avc1", b"dash", b"mmp4",
        b"M4V ", b"M4VH", b"M4VP", b"MSNV", b"XAVC", b"f4v ", b"F4V ",
    ]) {
        "mp4"
    } else {
        "iso-bmff"
    };
    let brand = String::from_utf8_lossy(major).trim().to_string();
    json!({"format": format, "brand": brand})
}

fn is_text(h: &[u8]) -> bool {
    if h.contains(&0) {
        return false;
    }
    match std::str::from_utf8(h) {
        Ok(_) => true,
        // A multi-byte character may be cut at the end of the sniffed head.
        Err(e) => e.error_len().is_none() && h.len() - e.valid_up_to() < 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(bytes: &[u8]) -> Value {
        let mut s = Sniff::default();
        for chunk in bytes.chunks(3) {
            s.feed(chunk);
        }
        s.finish().unwrap()
    }

    #[test]
    fn formats() {
        assert_eq!(run(b"%PDF-1.7\n%..."), json!({"format": "pdf", "version": "1.7"}));
        assert_eq!(run(b""), json!({"format": "empty"}));
        assert_eq!(run(b"hello\nworld")["format"], "text");
        assert_eq!(run(b"  <!DOCTYPE html><html>")["format"], "html");
        assert_eq!(run(b"\x00\x01\x02")["format"], "binary");
    }

    fn ftyp(major: &[u8; 4], compatible: &[&[u8; 4]]) -> Vec<u8> {
        let mut b = ((16 + 4 * compatible.len()) as u32).to_be_bytes().to_vec();
        b.extend_from_slice(b"ftyp");
        b.extend_from_slice(major);
        b.extend_from_slice(&[0, 0, 2, 0]);
        for c in compatible {
            b.extend_from_slice(*c);
        }
        b.extend_from_slice(b"\x00\x00\x00\x08free");
        b
    }

    #[test]
    fn media_formats() {
        let mut ts = vec![0u8; 800];
        let mut m2ts = vec![0u8; 800];
        for i in 0..4 {
            ts[i * 188] = 0x47;
            m2ts[4 + i * 192] = 0x47;
        }
        let mut bmp = b"BM\x36\x00\x00\x00\x00\x00\x00\x00\x36\x00\x00\x00\x28\x00\x00\x00".to_vec();
        bmp.extend_from_slice(&[0; 40]);
        let cases: Vec<(Vec<u8>, &str)> = vec![
            (b"RIFF\x24\x00\x00\x00WEBPVP8 ".to_vec(), "webp"),
            (b"RIFF\x24\x00\x00\x00WAVEfmt ".to_vec(), "wav"),
            (b"RIFF\x24\x00\x00\x00AVI LIST".to_vec(), "avi"),
            (b"RIFF\x24\x00\x00\x00CDXAfmt ".to_vec(), "riff"),
            (b"II*\x00\x08\x00\x00\x00".to_vec(), "tiff"),
            (b"MM\x00*\x00\x00\x00\x08".to_vec(), "tiff"),
            (bmp, "bmp"),
            (b"BMW owners' manual, chapter 1".to_vec(), "text"),
            (b"8BPS\x00\x01".to_vec(), "psd"),
            (b"FORM\x00\x00\x00\x10AIFFCOMM".to_vec(), "aiff"),
            (b"fLaC\x00\x00\x00\x22".to_vec(), "flac"),
            (b"OggS\x00\x02".to_vec(), "ogg"),
            (b"ID3\x03\x00\x00\x00\x00\x00\x00".to_vec(), "mp3"),
            (b"\xFF\xFB\x90\x64\x00".to_vec(), "mp3"),
            (b"\xFF\xFD\x90\x64\x00".to_vec(), "mpeg-audio"),
            (b"\xFF\xF1\x50\x80\x00".to_vec(), "aac"),
            (b"\xFF\xFEh\x00i\x00".to_vec(), "binary"),
            (b"\x1A\x45\xDF\xA3\x9F\x42\x82\x84webm".to_vec(), "webm"),
            (b"\x1A\x45\xDF\xA3\xA3\x42\x82\x88matroska".to_vec(), "matroska"),
            (b"\x30\x26\xB2\x75\x8E\x66\xCF\x11\xA6\xD9\x00\xAA\x00\x62\xCE\x6C\x00".to_vec(), "asf"),
            (b"FLV\x01\x05".to_vec(), "flv"),
            (ts, "mpeg-ts"),
            (m2ts, "mpeg-ts"),
            (b"\x00\x00\x01\xBA\x44\x00".to_vec(), "mpeg"),
            (b"\x00\x00\x00\x08wide\x00\x00\x00\x10mdat".to_vec(), "quicktime"),
            (b"the wide sea".to_vec(), "text"),
            (b"ID3 tags name the artist".to_vec(), "text"),
            (ftyp(b"isom", &[b"isom", b"iso2", b"avc1", b"mp41"]), "mp4"),
            (ftyp(b"qt  ", &[b"qt  "]), "quicktime"),
            (ftyp(b"M4A ", &[b"M4A ", b"isom"]), "m4a"),
            (ftyp(b"3gp4", &[b"3gp4"]), "3gp"),
            (ftyp(b"heic", &[b"mif1", b"heic"]), "heif"),
            (ftyp(b"mif1", &[b"mif1", b"avif", b"miaf"]), "avif"),
            (ftyp(b"crx ", &[b"crx ", b"isom"]), "iso-bmff"),
        ];
        for (bytes, format) in cases {
            let v = run(&bytes);
            assert_eq!(v["format"], format, "{bytes:?}: {v}");
            assert_eq!(sniff(&bytes, bytes.len() as u64), v, "chunking changes nothing");
        }
        assert_eq!(run(&ftyp(b"mp42", &[b"mp42", b"isom"])), json!({"format": "mp4", "brand": "mp42"}));
        // An ftyp box cut short within the sniffed head.
        assert_eq!(run(b"\x00\x00\x00\x20ftypisom\x00\x00")["format"], "mp4");
    }
}
