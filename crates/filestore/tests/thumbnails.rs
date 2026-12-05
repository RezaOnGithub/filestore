//! The thumbnail extractor with the real tools: ImageMagick, pdftoppm, and
//! ffmpeg with ffprobe. Each test makes its sample files with those tools
//! and is skipped, saying so, when a tool it needs is not installed.

mod common;

use std::fs;
use std::process::Command;

use common::{Env, dir, env};
use filestore::extract::ExtractorRequest;
use serde_json::{Value, json};

/// Whether every tool is installed; prints which one is not.
fn have(tools: &[&str]) -> bool {
    for t in tools {
        let arg = if *t == "pdftoppm" { "-v" } else { "-version" };
        if Command::new(t).arg(arg).output().is_err() {
            eprintln!("skipped: {t} is not installed");
            return false;
        }
    }
    true
}

fn make(program: &str, args: &[&str]) {
    let out = Command::new(program).args(args).output().unwrap();
    assert!(out.status.success(), "{program} {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn thumbnail(config: Value) -> Vec<ExtractorRequest> {
    vec![ExtractorRequest { name: "thumbnail".into(), config }]
}

/// The thumbnail payload of the file at `path`, under `config`.
fn payload(e: &Env, path: &str, config: &str) -> Option<Value> {
    let blob = e.state(path).unwrap().blob.unwrap();
    e.cat
        .conn
        .query_row(
            "SELECT d.payload FROM derived_metadata d JOIN blobs b ON b.id = d.blob_id
             WHERE b.public_id = ?1 AND d.extractor = 'thumbnail' AND d.config = ?2",
            [&blob, config],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .map(|p| serde_json::from_str(&p).unwrap())
}

/// Check a stored thumbnail: a PNG of the size its payload gives, without
/// timestamps or text. Returns its width and height.
fn stored(e: &Env, p: &Value) -> (u64, u64) {
    let bytes = fs::read(e.cat.dir().join(p["artifact"].as_str().unwrap())).unwrap();
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "{p}");
    let mut chunks = Vec::new();
    let mut i = 8;
    while i + 8 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
        chunks.push(String::from_utf8_lossy(&bytes[i + 4..i + 8]).into_owned());
        i += 12 + len;
    }
    for c in ["tIME", "tEXt", "zTXt", "iTXt", "eXIf"] {
        assert!(!chunks.iter().any(|x| x == c), "{c} in {chunks:?}");
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().unwrap()) as u64;
    let h = u32::from_be_bytes(bytes[20..24].try_into().unwrap()) as u64;
    assert_eq!((p["width"].as_u64(), p["height"].as_u64()), (Some(w), Some(h)));
    assert_eq!(p["size"].as_u64(), Some(bytes.len() as u64));
    (w, h)
}

/// Run every thumbnail again; identical output records no conflict.
fn assert_reproducible(e: &mut Env, config: Value) {
    e.cat.extraction.skip_existing = false;
    let r = e.verify_extracting(vec![dir("", None)], thumbnail(config));
    e.cat.extraction.skip_existing = true;
    assert!(r.summary["counts"]["extractor_runs"].as_u64().unwrap() > 0);
    assert_eq!(r.summary["counts"]["extractor_failures"], 0, "{:#}", r.summary);
    assert_eq!(e.count("SELECT count(*) FROM diagnostics WHERE code = 'extractor_output_conflict'"), 0);
}

#[test]
fn imagemagick_scales_images_down_and_never_up() {
    if !have(&["magick"]) {
        return;
    }
    let mut e = env();
    let p = |name: &str| e.root.join(name).display().to_string();
    make("magick", &["-size", "640x400", "gradient:red-blue", &p("wide.png")]);
    make("magick", &["-size", "300x900", "gradient:white-black", &p("tall.jpg")]);
    make("magick", &["-size", "100x50", "xc:green", &p("small.gif")]);

    let r = e.verify_extracting(vec![dir("", None)], thumbnail(json!({})));
    assert_eq!(r.outcome, "succeeded", "{:#}", r.summary);
    assert_eq!(r.summary["counts"]["extractor_failures"], 0, "{:#}", r.summary);
    let config = r#"{"size":256}"#;
    for (path, size) in [("wide.png", (256, 160)), ("tall.jpg", (85, 256)), ("small.gif", (100, 50))] {
        let p = payload(&e, path, config).unwrap_or_else(|| panic!("no thumbnail for {path}"));
        assert_eq!(p["source"], "image");
        assert_eq!(stored(&e, &p), size, "{path}");
    }
    assert_reproducible(&mut e, json!({}));

    // Another size is another identity, with a file of its own.
    e.verify_extracting(vec![dir("", None)], thumbnail(json!({"size": 64})));
    let small = payload(&e, "wide.png", r#"{"size":64}"#).unwrap();
    assert_eq!(stored(&e, &small), (64, 40));
    assert_ne!(small["artifact"], payload(&e, "wide.png", config).unwrap()["artifact"]);
    e.assert_rebuild_matches();
}

/// A one-page PDF, US Letter, with some text and a filled rectangle.
fn pdf() -> Vec<u8> {
    let content = b"BT /F1 48 Tf 72 700 Td (Hello) Tj ET 0 0 1 rg 72 72 200 300 re f";
    let objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_vec(),
        [format!("<< /Length {} >>\nstream\n", content.len()).as_bytes(), content, b"\nendstream"].concat(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend(o);
        out.extend(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for o in offsets {
        out.extend(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
    out
}

#[test]
fn pdftoppm_renders_the_first_page() {
    if !have(&["pdftoppm"]) {
        return;
    }
    let mut e = env();
    e.write("doc.pdf", &pdf());
    let r = e.verify_extracting(vec![dir("", None)], thumbnail(json!({})));
    assert_eq!(r.summary["counts"]["extractor_failures"], 0, "{:#}", r.summary);
    let p = payload(&e, "doc.pdf", r#"{"size":256}"#).unwrap();
    assert_eq!(p["source"], "page");
    // 612 × 792 points, fitted into 256 × 256.
    assert_eq!(stored(&e, &p), (198, 256));
    assert_reproducible(&mut e, json!({}));
    e.assert_rebuild_matches();
}

#[test]
fn ffmpeg_takes_the_cover_or_a_frame_and_bare_audio_has_no_thumbnail() {
    if !have(&["ffmpeg", "ffprobe"]) {
        return;
    }
    let mut e = env();
    let samples = e._tmp.path().join("samples");
    fs::create_dir_all(&samples).unwrap();
    let s = |name: &str| samples.join(name).display().to_string();
    let p = |name: &str| e.root.join(name).display().to_string();
    let ffmpeg = |args: &[&str]| make("ffmpeg", &[&["-nostdin", "-v", "error", "-y"], args].concat());
    ffmpeg(&["-f", "lavfi", "-i", "color=c=blue:s=400x300", "-frames:v", "1", &s("cover.jpg")]);
    let lame = Command::new("ffmpeg").args(["-hide_banner", "-encoders"]).output().unwrap();
    if !String::from_utf8_lossy(&lame.stdout).contains("libmp3lame") {
        eprintln!("skipped: ffmpeg cannot encode MP3 (no libmp3lame)");
        return;
    }
    ffmpeg(&["-f", "lavfi", "-i", "sine=frequency=440:duration=1", "-c:a", "libmp3lame", &p("bare.mp3")]);
    ffmpeg(&[
        "-i", &p("bare.mp3"), "-i", &s("cover.jpg"), "-map", "0:a", "-map", "1:v", "-c", "copy",
        "-id3v2_version", "3", "-disposition:v", "attached_pic", &p("cover.mp3"),
    ]);
    ffmpeg(&["-f", "lavfi", "-i", "testsrc=size=320x240:rate=10:duration=2", "-c:v", "mpeg4", &p("clip.mp4")]);

    let r = e.verify_extracting(vec![dir("", None)], thumbnail(json!({})));
    assert_eq!(r.outcome, "succeeded", "{:#}", r.summary);
    assert_eq!(r.summary["counts"]["extractor_failures"], 0, "{:#}", r.summary);
    let config = r#"{"size":256}"#;
    let cover = payload(&e, "cover.mp3", config).unwrap();
    assert_eq!(cover["source"], "cover");
    assert_eq!(stored(&e, &cover), (256, 192));
    let frame = payload(&e, "clip.mp4", config).unwrap();
    assert_eq!(frame["source"], "frame");
    assert_eq!(stored(&e, &frame), (256, 192));
    // Audio alone: a result that says so, without an artifact, and no
    // diagnostic.
    let bare = payload(&e, "bare.mp3", config).unwrap();
    assert_eq!(bare["source"], "none");
    assert!(bare.get("artifact").is_none(), "{bare}");
    assert_eq!(e.count("SELECT count(*) FROM diagnostics WHERE code LIKE 'extractor%'"), 0);
    assert_reproducible(&mut e, json!({}));
    e.assert_rebuild_matches();
}
