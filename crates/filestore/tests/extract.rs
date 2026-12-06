//! Extractors: which run, what a scan records about them, and the thumbnail
//! extractor with scripts standing in for its tools.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::{Env, big, dir, env, file};
use filestore::extract::ExtractorRequest;
use filestore::scan::{self, Operation, RunOutcome, ScanRequest};
use filestore::{Catalog, Error, artifacts, query};
use serde_json::{Value, json};

fn request(name: &str, config: Value) -> ExtractorRequest {
    ExtractorRequest { name: name.into(), config }
}

#[test]
fn only_verify_names_extractors_and_only_known_ones() {
    let e = env();
    e.write("a.txt", b"a");
    let submit = |operation, extractors| {
        scan::submit(&e.cat.conn, &ScanRequest { operation, targets: vec![dir("", None)], extractors }, None)
    };
    for op in [Operation::Check, Operation::Inventory] {
        let err = submit(op, vec![request("thumbnail", json!({}))]).unwrap_err();
        assert!(matches!(&err, Error::Invalid(m) if m.contains("only a verify request")), "{op:?}: {err}");
    }
    let err = submit(Operation::Verify, vec![request("nope", json!({}))]).unwrap_err();
    assert!(matches!(&err, Error::Invalid(m) if m.contains("unknown extractor")), "{err}");
    let err = submit(Operation::Verify, vec![request("sniff", json!({}))]).unwrap_err();
    assert!(matches!(&err, Error::Invalid(m) if m.contains("every full read")), "{err}");
    assert_eq!(e.count("SELECT count(*) FROM scans"), 0, "nothing was queued");

    // The schema keeps Check and Inventory requests extractor-free as well.
    let sql = "INSERT INTO scans (public_id, operation, targets, extractors, requested_at)
               VALUES ('scan_x', 'check', '[]', '[{\"name\":\"thumbnail\",\"config\":\"{}\"}]', 0)";
    assert!(e.cat.conn.execute(sql, []).is_err());
}

#[test]
fn the_policy_records_the_extractors_that_ran() {
    let e = env();
    e.write("a.txt", b"a");
    let ran = |r: RunOutcome| -> Value {
        let scan = query::scan_detail(&e.cat.conn, r.scan_id).unwrap().scan;
        assert_eq!(scan.extractors, json!([]), "nothing requested");
        scan.policy.unwrap()["extractors"].clone()
    };
    let sniff = json!([{"name": "sniff", "version": "2", "config": "{}"}]);
    assert_eq!(ran(e.scan(Operation::Inventory, vec![dir("", None)])), Value::Null, "Inventory reads no content");
    assert_eq!(ran(e.scan(Operation::Verify, vec![dir("", None)])), sniff);
    assert_eq!(ran(e.scan(Operation::Check, vec![dir("", None)])), sniff);
}

// ----- the thumbnail extractor, with scripts standing in for its tools ------

/// The start of a PNG of the given size: enough for the extractor's checks.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    b.extend(width.to_be_bytes());
    b.extend(height.to_be_bytes());
    b.extend([8, 2, 0, 0, 0, 0, 0, 0, 0]);
    b.extend(b"\x00\x00\x00\x00IEND\xaeB`\x82");
    b
}

/// A file that `sniff` takes for a PNG image, different for each seed.
fn image(seed: u8) -> Vec<u8> {
    let mut b = png(640, 480);
    b.extend(big(seed, 4096));
    b
}

fn thumbnail() -> Vec<ExtractorRequest> {
    vec![request("thumbnail", json!({}))]
}

/// Install shell scripts as the thumbnail extractor's tools. Each answers a
/// version query; otherwise `magick` runs `magick_body` and the others fail.
/// Returns the directory that holds them, for the files a test shares with
/// its scripts.
fn fake_tools(e: &mut Env, magick_body: &str) -> PathBuf {
    fake_tool_set(e, &[("magick", magick_body)])
}

/// `fake_tools` with a body for each named tool; the others fail.
fn fake_tool_set(e: &mut Env, bodies: &[(&str, &str)]) -> PathBuf {
    let tools = e._tmp.path().join("tools");
    fs::create_dir_all(&tools).unwrap();
    for name in ["magick", "pdftoppm", "ffmpeg", "ffprobe"] {
        let body = bodies.iter().find(|(n, _)| *n == name).map_or("exit 1", |(_, b)| b);
        let path = tools.join(name);
        // A version query is the only argument: `ffprobe -v error …` is not one.
        let script = format!("#!/bin/sh\ncase \"$*\" in -version|-v) echo '{name} version fake-1'; exit 0;; esac\n{body}\n");
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let x = &mut e.cat.extraction;
    (x.magick, x.pdftoppm, x.ffmpeg, x.ffprobe) =
        (tools.join("magick"), tools.join("pdftoppm"), tools.join("ffmpeg"), tools.join("ffprobe"));
    tools
}

/// Payloads of the stored thumbnail results, oldest first.
fn thumbnails(e: &Env) -> Vec<Value> {
    let mut stmt = e
        .cat
        .conn
        .prepare("SELECT payload FROM derived_metadata WHERE extractor = 'thumbnail' ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
        .collect()
}

fn diagnostics(e: &Env, code: &str) -> Vec<String> {
    let mut stmt = e.cat.conn.prepare("SELECT message FROM diagnostics WHERE code = ?1 ORDER BY id").unwrap();
    stmt.query_map([code], |r| r.get(0)).unwrap().map(|m| m.unwrap()).collect()
}

/// Files under `<catalog>/artifacts`, relative to the catalog.
fn artifact_files(e: &Env) -> Vec<String> {
    let top = e.cat.dir().join("artifacts");
    let mut out = Vec::new();
    for d in fs::read_dir(&top).into_iter().flatten() {
        let d = d.unwrap().path();
        for f in fs::read_dir(&d).unwrap() {
            out.push(f.unwrap().path().strip_prefix(e.cat.dir()).unwrap().display().to_string());
        }
    }
    out.sort();
    out
}

fn policy(e: &Env, r: &RunOutcome) -> Value {
    query::scan_detail(&e.cat.conn, r.scan_id).unwrap().scan.policy.unwrap()
}

#[test]
fn a_thumbnail_is_made_from_the_open_file_and_stored_as_an_artifact() {
    let mut e = env();
    let tools = e._tmp.path().join("tools");
    let (log, seen, out) = (tools.join("log"), tools.join("seen"), tools.join("out.png"));
    fake_tools(
        &mut e,
        &format!("echo \"$@\" >> {}\ncat /dev/fd/3 > {}\ncat {}", log.display(), seen.display(), out.display()),
    );
    fs::write(&out, png(256, 192)).unwrap();
    let content = image(1);
    e.write("pics/a.png", &content);

    // A Verify that does not name the extractor runs no tool.
    let r = e.scan(Operation::Verify, vec![dir("", None)]);
    assert_eq!(r.summary["counts"]["extractor_runs"], 0);
    assert!(!log.exists());
    assert!(thumbnails(&e).is_empty());

    let r = e.verify_extracting(vec![dir("", None)], thumbnail());
    assert_eq!(r.outcome, "succeeded", "{:#}", r.summary);
    assert_eq!(r.summary["counts"]["extractor_runs"], 1);
    assert_eq!(fs::read(&seen).unwrap(), content, "the tool read the file as descriptor 3");
    let args = fs::read_to_string(&log).unwrap();
    assert!(args.contains("png:/dev/fd/3[0]"), "{args}");
    assert!(!args.contains("a.png") && !args.contains(e.root.to_str().unwrap()), "no path: {args}");

    let blob = e.state("pics/a.png").unwrap().blob.unwrap();
    let t = thumbnails(&e);
    assert_eq!(t.len(), 1);
    let rel = t[0]["artifact"].as_str().unwrap();
    assert!(rel.starts_with(&format!("artifacts/{blob}/thumbnail-")) && rel.ends_with(".png"), "{rel}");
    assert_eq!(t[0]["media_type"], "image/png");
    assert_eq!(t[0]["source"], "image");
    assert_eq!((t[0]["width"].as_u64(), t[0]["height"].as_u64()), (Some(256), Some(192)));
    assert_eq!(t[0]["size"].as_u64(), Some(png(256, 192).len() as u64));
    assert_eq!(fs::read(e.cat.dir().join(rel)).unwrap(), png(256, 192));
    assert_eq!(artifact_files(&e), vec![rel.to_string()]);

    let ran = policy(&e, &r)["extractors"].clone();
    let thumb = ran.as_array().unwrap().iter().find(|x| x["name"] == "thumbnail").unwrap();
    assert_eq!(thumb["config"], r#"{"size":256}"#);
    let version = thumb["version"].as_str().unwrap();
    assert!(version.starts_with("1;magick=fake-1;pdftoppm=fake-1;ffmpeg=fake-1;ffprobe=fake-1"), "{version}");
    assert_eq!(query::scan_detail(&e.cat.conn, r.scan_id).unwrap().scan.extractors[0]["name"], "thumbnail");

    // No content digest in any payload, artifact path included.
    let leaks = "SELECT count(*) FROM derived_metadata d, blobs b WHERE instr(lower(d.payload), lower(hex(b.digest))) > 0";
    assert_eq!(e.count(leaks), 0);
    // The artifact's own hash detects a differing re-run; Blob detail
    // leaves it out.
    let hash = t[0]["blake3"].as_str().unwrap();
    let detail = query::to_json(&query::blob_detail(&e.cat, &blob).unwrap());
    assert!(!detail.to_string().contains(hash), "{detail}");
    let shown = detail["metadata"].as_array().unwrap().iter().find(|m| m["extractor"] == "thumbnail").unwrap();
    assert_eq!(shown["payload"]["artifact"], rel);
    e.assert_rebuild_matches();
}

#[test]
fn a_file_changed_while_the_tool_runs_is_unstable_and_keeps_no_thumbnail() {
    let mut e = env();
    e.write("a.png", &image(1));
    let out = e._tmp.path().join("tools/out.png");
    let path = e.root.join("a.png");
    fake_tools(&mut e, &format!("printf x >> '{}'\ncat {}", path.display(), out.display()));
    fs::write(&out, png(16, 16)).unwrap();

    let r = e.verify_extracting(vec![file("a.png")], thumbnail());
    assert_eq!(r.summary["gaps_by_code"]["unstable"], 1, "{:#}", r.summary);
    assert_eq!(r.summary["counts"]["extractor_runs"], 2, "the retry ran it again");
    assert_eq!(e.count("SELECT count(*) FROM blobs"), 0);
    assert!(thumbnails(&e).is_empty());
    assert!(artifact_files(&e).is_empty(), "no artifact is written for an unstable read");
    e.assert_rebuild_matches();
}

#[test]
fn the_tools_read_the_opened_file_not_what_is_at_its_path_now() {
    let mut e = env();
    // An MP3 with a cover, so that two tools run: ffprobe, then ffmpeg.
    let mut original = b"ID3\x03\x00\x00\x00\x00\x00\x00".to_vec();
    original.extend(big(1, 4096));
    e.write("d/a.mp3", &original);
    let tools = e._tmp.path().join("tools");
    let (probed, grabbed, out) = (tools.join("probed"), tools.join("grabbed"), tools.join("out.png"));
    let d = e.root.join("d").display().to_string();
    // ffprobe swaps the parent directory: the path then names other bytes,
    // while the opened file itself is untouched, its ctime included, so the
    // read stays stable. A tool given the path, or a handle reopened from
    // it for the next tool, would read "other".
    let streams = r#"{"streams": [{"index": 0, "codec_type": "audio", "disposition": {"attached_pic": 0}},
                                  {"index": 1, "codec_type": "video", "disposition": {"attached_pic": 1}}]}"#;
    let ffprobe = format!(
        "mv '{d}' '{d}-moved'\nmkdir '{d}'\nprintf other > '{d}/a.mp3'\ncat /dev/fd/3 > '{}'\necho '{streams}'",
        probed.display()
    );
    let ffmpeg = format!("cat /dev/fd/3 > '{}'\ncat '{}'", grabbed.display(), out.display());
    fake_tool_set(&mut e, &[("ffprobe", &ffprobe), ("ffmpeg", &ffmpeg)]);
    fs::write(&out, png(16, 16)).unwrap();

    let r = e.verify_extracting(vec![file("d/a.mp3")], thumbnail());
    assert_eq!(r.summary["counts"]["extractor_failures"], 0, "{:#}", r.summary);
    assert_eq!(fs::read(&probed).unwrap(), original, "ffprobe read the opened file");
    assert_eq!(fs::read(&grabbed).unwrap(), original, "so did ffmpeg, after the swap");
    assert_eq!(fs::read(e.root.join("d-moved/a.mp3")).unwrap(), original);
    assert_eq!(fs::read(e.root.join("d/a.mp3")).unwrap(), b"other");
    let (content, location, blob): (String, String, i64) = e
        .cat
        .conn
        .query_row(
            "SELECT x.content, x.location_check, x.recognized_blob_id FROM reads r
             JOIN read_results x ON x.read_id = r.id JOIN locations l ON l.id = r.location_id
             WHERE l.path = CAST('d/a.mp3' AS BLOB)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((content.as_str(), location.as_str()), ("full_recognition", "contradicted"));
    let size: i64 = e.cat.conn.query_row("SELECT size FROM blobs WHERE id = ?1", [blob], |r| r.get(0)).unwrap();
    assert_eq!(size as usize, original.len(), "the Blob is the original content");
    let sql = format!(
        "SELECT count(*) FROM derived_metadata WHERE blob_id = {blob} AND extractor = 'thumbnail'
           AND json_extract(payload, '$.source') = 'cover'"
    );
    assert_eq!(e.count(&sql), 1, "and the thumbnail is stored for it");
    e.assert_rebuild_matches();
}

#[test]
fn an_existing_thumbnail_is_not_made_again() {
    let mut e = env();
    let tools = e._tmp.path().join("tools");
    let (log, out) = (tools.join("log"), tools.join("out.png"));
    fake_tools(&mut e, &format!("echo run >> {}\ncat {}", log.display(), out.display()));
    fs::write(&out, png(32, 32)).unwrap();
    e.write("a.png", &image(1));
    e.write("b.png", &image(2));
    e.write("copy-of-a.png", &image(1));
    let runs = || fs::read_to_string(&log).unwrap_or_default().lines().count();

    let r = e.verify_extracting(vec![dir("", None)], thumbnail());
    assert_eq!(r.summary["counts"]["extractor_runs"], 2, "the copy's content already has one");
    assert_eq!(runs(), 2);
    let r = e.verify_extracting(vec![dir("", None)], thumbnail());
    assert_eq!(r.summary["counts"]["extractor_runs"], 0);
    assert_eq!(runs(), 2);
    assert_eq!(thumbnails(&e).len(), 2);
    assert!(diagnostics(&e, "extractor_output_conflict").is_empty());
    e.assert_rebuild_matches();
}

#[test]
fn views_show_the_thumbnail_of_the_default_size_first() {
    let mut e = env();
    let out = e._tmp.path().join("tools/out.png");
    fake_tools(&mut e, &format!("cat {}", out.display()));
    fs::write(&out, png(16, 16)).unwrap();
    e.write("a.png", &image(1));
    e.write("b.png", &image(2));
    let large = vec![request("thumbnail", json!({"size": 1024}))];
    e.verify_extracting(vec![file("a.png")], thumbnail());
    e.verify_extracting(vec![file("a.png"), file("b.png")], large);

    // The artifact name of a Blob's result under a configuration.
    let artifact = |path: &str, config: &str| -> String {
        let blob = e.state(path).unwrap().blob.unwrap();
        let rel: String = e
            .cat
            .conn
            .query_row(
                "SELECT json_extract(d.payload, '$.artifact') FROM derived_metadata d JOIN blobs b ON b.id = d.blob_id
                 WHERE b.public_id = ?1 AND d.extractor = 'thumbnail' AND d.config = ?2",
                [&blob, config],
                |r| r.get(0),
            )
            .unwrap();
        rel.rsplit('/').next().unwrap().to_string()
    };
    let shown = |path: &str| {
        let blob = e.state(path).unwrap().blob.unwrap();
        let detail = query::blob_detail(&e.cat, &blob).unwrap().thumbnail;
        let entry = query::location_detail(&e.cat, path).unwrap().current.unwrap().thumbnail;
        assert_eq!(detail, entry, "{path}: Blob detail and entry agree");
        entry
    };
    let (default, large) = (r#"{"size":256}"#, r#"{"size":1024}"#);
    assert_ne!(artifact("a.png", default), artifact("a.png", large));
    // A newer result of another size does not replace the default one.
    assert_eq!(shown("a.png"), Some(artifact("a.png", default)));
    // Without a default-size result, the newest of any size is shown.
    assert_eq!(shown("b.png"), Some(artifact("b.png", large)));
    e.assert_rebuild_matches();
}

#[test]
fn a_tool_past_the_deadline_is_killed_and_the_content_stands() {
    let mut e = env();
    e.write("a.png", &image(1));
    fake_tools(&mut e, "sleep 30");
    e.cat.extraction.deadline = Duration::from_millis(500);

    let started = Instant::now();
    let r = e.verify_extracting(vec![file("a.png")], thumbnail());
    assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
    assert_eq!(r.outcome, "succeeded", "a failed extractor is no gap: {:#}", r.summary);
    assert_eq!(r.summary["counts"]["extractor_failures"], 1);
    assert_eq!(e.state("a.png").unwrap().content, "verified");
    let msgs = diagnostics(&e, "extractor_timeout");
    assert_eq!(msgs.len(), 1);
    assert!(msgs[0].contains("magick") && msgs[0].contains("killed"), "{msgs:?}");
    assert!(thumbnails(&e).is_empty());
    assert!(artifact_files(&e).is_empty());
    e.assert_rebuild_matches();
}

#[test]
fn a_stopped_tool_leaves_no_files_behind() {
    let mut e = env();
    e.write("a.png", &image(1));
    let log = e._tmp.path().join("tools/cwd");
    // Write where ImageMagick puts its pixel cache and where the program
    // runs, then outlast the deadline.
    fake_tools(
        &mut e,
        &format!("echo cache > \"$TMPDIR/magick-cache\"\necho here > here\npwd > {}\nsleep 30 & wait", log.display()),
    );
    e.cat.extraction.deadline = Duration::from_millis(500);

    e.verify_extracting(vec![file("a.png")], thumbnail());
    assert_eq!(diagnostics(&e, "extractor_timeout").len(), 1);
    let cwd = PathBuf::from(fs::read_to_string(&log).unwrap().trim());
    let scratch = e.cat.dir().join("tmp");
    assert_eq!(cwd.parent(), Some(scratch.as_path()), "the tool ran in a scratch directory in the catalog");
    assert!(!cwd.exists(), "which is gone, with what the tool wrote");
    assert_eq!(fs::read_dir(&scratch).unwrap().count(), 0);
    let tree: Vec<_> = fs::read_dir(&e.root).unwrap().map(|f| f.unwrap().file_name()).collect();
    assert_eq!(tree, vec!["a.png"], "nothing was written into the scanned tree");
}

#[test]
fn a_lost_artifact_file_is_made_again() {
    let mut e = env();
    let out = e._tmp.path().join("tools/out.png");
    fake_tools(&mut e, &format!("cat {}", out.display()));
    fs::write(&out, png(16, 16)).unwrap();
    e.write("a.png", &image(1));
    e.verify_extracting(vec![file("a.png")], thumbnail());
    let blob = e.state("a.png").unwrap().blob.unwrap();
    let rel = thumbnails(&e)[0]["artifact"].as_str().unwrap().to_string();
    let name = rel.rsplit('/').next().unwrap().to_string();
    let path = e.cat.dir().join(&rel);
    let stored = fs::read(&path).unwrap();

    fs::remove_file(&path).unwrap();
    // The result stays, and views still name the artifact, but it cannot
    // be read.
    let lost = artifacts::read(&e.cat.conn, e.cat.dir(), &blob, &name);
    assert!(matches!(&lost, Err(Error::NotFound(m)) if m.contains("missing")), "{:?}", lost.err());
    assert_eq!(query::blob_detail(&e.cat, &blob).unwrap().thumbnail.as_deref(), Some(name.as_str()));

    // A thumbnail Verify runs the tool again and puts the same bytes back.
    let r = e.verify_extracting(vec![file("a.png")], thumbnail());
    assert_eq!(r.summary["counts"]["extractor_runs"], 1);
    assert_eq!(fs::read(&path).unwrap(), stored);
    assert_eq!(artifacts::read(&e.cat.conn, e.cat.dir(), &blob, &name).unwrap().bytes, stored);
    assert_eq!(thumbnails(&e).len(), 1);
    assert!(diagnostics(&e, "extractor_output_conflict").is_empty());

    // Bytes that differ from the recorded hash are a conflict, and are not
    // written in the lost file's place.
    fs::remove_file(&path).unwrap();
    fs::write(&out, png(20, 20)).unwrap();
    e.verify_extracting(vec![file("a.png")], thumbnail());
    assert_eq!(diagnostics(&e, "extractor_output_conflict").len(), 1);
    assert!(!path.exists());
    assert_eq!(thumbnails(&e).len(), 1);
    e.assert_rebuild_matches();
}

#[test]
fn a_rerun_that_differs_is_a_conflict_and_the_first_result_stays() {
    let mut e = env();
    let tools = e._tmp.path().join("tools");
    let (flag, first, second) = (tools.join("ran"), tools.join("first.png"), tools.join("second.png"));
    fake_tools(
        &mut e,
        &format!(
            "if [ -e {flag} ]; then cat {second}; else touch {flag}; cat {first}; fi",
            flag = flag.display(),
            first = first.display(),
            second = second.display()
        ),
    );
    fs::write(&first, png(200, 100)).unwrap();
    fs::write(&second, png(100, 200)).unwrap();
    // Re-running an extractor whose result exists happens only in tests.
    e.cat.extraction.skip_existing = false;
    e.write("a.png", &image(1));

    e.verify_extracting(vec![file("a.png")], thumbnail());
    let before = thumbnails(&e);
    assert_eq!(before[0]["width"], 200);
    let r = e.verify_extracting(vec![file("a.png")], thumbnail());
    assert_eq!(r.summary["counts"]["extractor_runs"], 1);
    assert_eq!(diagnostics(&e, "extractor_output_conflict").len(), 1);
    assert_eq!(thumbnails(&e), before, "the first result is kept");
    let rel = before[0]["artifact"].as_str().unwrap();
    assert_eq!(fs::read(e.cat.dir().join(rel)).unwrap(), png(200, 100), "and so is its file");
    assert_eq!(artifact_files(&e).len(), 1);
    e.assert_rebuild_matches();
}

#[test]
fn a_missing_tool_is_a_diagnostic_and_the_content_stands() {
    let mut e = env();
    e.write("a.png", &image(1));
    let tools = fake_tools(&mut e, "exit 1");
    e.cat.extraction.magick = tools.join("not-installed");

    let r = e.verify_extracting(vec![file("a.png")], thumbnail());
    assert_eq!(r.outcome, "succeeded", "{:#}", r.summary);
    assert_eq!(e.state("a.png").unwrap().content, "verified");
    assert_eq!(diagnostics(&e, "extractor_tool_missing"), vec!["thumbnail: magick is not installed"]);
    assert!(thumbnails(&e).is_empty());
    let ran = policy(&e, &r)["extractors"].clone();
    let thumb = ran.as_array().unwrap().iter().find(|x| x["name"] == "thumbnail").unwrap();
    assert!(thumb["version"].as_str().unwrap().contains(";magick=missing;"), "{thumb}");
    e.assert_rebuild_matches();
}

#[test]
fn a_failed_run_is_recorded_for_its_blob_under_its_identity() {
    let mut e = env();
    e.write("a.png", &image(1));
    e.write("b.png", &image(2));
    e.write("notes.txt", b"not an image");
    let tools = fake_tools(&mut e, "echo broken >&2\nexit 3");

    let r = e.verify_extracting(vec![dir("", None)], thumbnail());
    assert_eq!(r.summary["counts"]["extractor_failures"], 2, "{:#}", r.summary);
    assert_eq!(diagnostics(&e, "extractor_failed").len(), 2);
    let ran = policy(&e, &r)["extractors"].clone();
    let thumb = ran.as_array().unwrap().iter().find(|x| x["name"] == "thumbnail").unwrap().clone();
    // (Blob, extractor, version, config, code, scan, whether the read recognized that Blob)
    let failures = |e: &Env| -> Vec<(String, String, String, String, String, i64, bool)> {
        let mut stmt = e
            .cat
            .conn
            .prepare(
                "SELECT b.public_id, f.extractor, f.version, f.config, f.code, f.scan_id, x.recognized_blob_id = f.blob_id
                 FROM extractor_failures f JOIN blobs b ON b.id = f.blob_id JOIN read_results x ON x.read_id = f.read_id
                 ORDER BY f.id",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    let (a, b) = (e.state("a.png").unwrap().blob.unwrap(), e.state("b.png").unwrap().blob.unwrap());
    let rows = failures(&e);
    assert_eq!(rows.iter().map(|f| f.0.clone()).collect::<Vec<_>>(), vec![a.clone(), b], "one per Blob, none for the text");
    for f in &rows {
        assert_eq!((f.1.as_str(), f.2.as_str(), f.3.as_str()), ("thumbnail", thumb["version"].as_str().unwrap(), thumb["config"].as_str().unwrap()));
        assert_eq!((f.4.as_str(), f.5, f.6), ("extractor_failed", r.scan_id, true), "{f:?}");
    }

    // A missing tool is another identity, with its own code.
    e.cat.extraction.magick = tools.join("not-installed");
    let r = e.verify_extracting(vec![file("a.png")], thumbnail());
    let last = failures(&e).pop().unwrap();
    assert_eq!((last.0.as_str(), last.4.as_str(), last.5), (a.as_str(), "extractor_tool_missing", r.scan_id));
    assert!(last.2.contains(";magick=missing;"), "{}", last.2);

    // Evidence: never changed or removed, and added only while a scan runs.
    for sql in [
        "UPDATE extractor_failures SET code = 'extractor_timeout'",
        "DELETE FROM extractor_failures",
        "INSERT INTO extractor_failures (blob_id, extractor, version, config, code, scan_id, read_id, created_at)
         SELECT blob_id, extractor, version, config, code, scan_id, read_id, created_at FROM extractor_failures LIMIT 1",
    ] {
        assert!(e.cat.conn.execute(sql, []).is_err(), "{sql} must be rejected");
    }
    assert_eq!(failures(&e).len(), 3);
    e.assert_rebuild_matches();
}

#[test]
fn opening_the_catalog_removes_artifacts_that_no_result_refers_to() {
    let mut e = env();
    let out = e._tmp.path().join("tools/out.png");
    fake_tools(&mut e, &format!("cat {}", out.display()));
    fs::write(&out, png(16, 16)).unwrap();
    e.write("a.png", &image(1));
    e.verify_extracting(vec![file("a.png")], thumbnail());
    let kept = artifact_files(&e);
    assert_eq!(kept.len(), 1);
    let blob = e.state("a.png").unwrap().blob.unwrap();
    for orphan in [
        format!("artifacts/{blob}/thumbnail-0000000000000000.png"),
        "artifacts/blob_gone/x.png".into(),
        "tmp/run_of_a_dead_process/magick-cache".into(),
    ] {
        let p = e.cat.dir().join(orphan);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"left by a rolled-back result").unwrap();
    }

    let common::Env { _tmp, cat, .. } = e;
    let dir = cat.dir().to_path_buf();
    drop(cat);
    let cat = Catalog::open(&dir).unwrap();
    assert_eq!(cat.swept, 2);
    assert!(dir.join(&kept[0]).exists());
    assert!(!dir.join("artifacts/blob_gone").exists());
    assert!(!dir.join("tmp").exists(), "scratch directories are removed too");
    assert_eq!(fs::read_dir(dir.join(format!("artifacts/{blob}"))).unwrap().count(), 1);
}
