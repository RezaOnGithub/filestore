//! The thumbnail override (DESIGN.md §11): "the thumbnail shown for Blob X
//! comes from Blob Y", a semantic operation logged with before and after
//! values. Scripts stand in for the thumbnail tools.

mod common;

use std::fs;

use common::{Env, env, fake_tool_set, file, image, png, thumbnail};
use filestore::semantic::{self, OpView};
use filestore::Error;
use serde_json::json;

/// Tools that make a thumbnail of any image; audio has no cover.
fn tools(e: &mut Env) {
    let out = e._tmp.path().join("out.png");
    fs::write(&out, png(16, 16)).unwrap();
    let streams = r#"{"streams": [{"index": 0, "codec_type": "audio", "disposition": {"attached_pic": 0}}]}"#;
    fake_tool_set(e, &[("magick", &format!("cat {}", out.display())), ("ffprobe", &format!("echo '{streams}'"))]);
}

fn blob_at(e: &Env, path: &str) -> String {
    e.state(path).unwrap().blob.unwrap()
}

fn ops(e: &Env) -> Vec<OpView> {
    semantic::history(&e.cat.conn, 100).unwrap()
}

fn overrides(e: &Env) -> i64 {
    e.count("SELECT count(*) FROM thumbnail_overrides")
}

#[test]
fn setting_and_clearing_are_logged_with_before_and_after() {
    let mut e = env();
    tools(&mut e);
    e.write("video.png", &image(1));
    e.write("cover.png", &image(2));
    e.write("other.png", &image(3));
    e.verify_extracting(vec![file("cover.png"), file("other.png")], thumbnail());
    e.scan(filestore::scan::Operation::Verify, vec![file("video.png")]);
    let (x, y, z) = (blob_at(&e, "video.png"), blob_at(&e, "cover.png"), blob_at(&e, "other.png"));

    semantic::set_thumbnail_override(&e.cat.conn, &x, &y).unwrap();
    let op = &ops(&e)[0];
    assert_eq!(op.kind, "set_thumbnail_override");
    assert_eq!(op.changes, json!([{"entity": {"thumbnail_of": x}, "before": null, "after": y}]));
    assert!(op.summary.contains(&x) && op.summary.contains(&y), "{}", op.summary);
    assert_eq!(semantic::thumbnail_override(&e.cat.conn, e.count(&format!("SELECT id FROM blobs WHERE public_id = '{x}'"))).unwrap(), Some(y.clone()));

    // The same override again: nothing new.
    semantic::set_thumbnail_override(&e.cat.conn, &x, &y).unwrap();
    assert_eq!(ops(&e).len(), 1);

    // Another one replaces it.
    semantic::set_thumbnail_override(&e.cat.conn, &x, &z).unwrap();
    assert_eq!(ops(&e)[0].changes, json!([{"entity": {"thumbnail_of": x}, "before": y, "after": z}]));
    assert_eq!(overrides(&e), 1, "one row per Blob");

    semantic::clear_thumbnail_override(&e.cat.conn, &x).unwrap();
    let op = &ops(&e)[0];
    assert_eq!(op.kind, "clear_thumbnail_override");
    assert_eq!(op.changes, json!([{"entity": {"thumbnail_of": x}, "before": z, "after": null}]));
    assert_eq!(overrides(&e), 0);
    // Clearing when none is set: nothing new.
    semantic::clear_thumbnail_override(&e.cat.conn, &x).unwrap();
    assert_eq!(ops(&e).len(), 3);
    e.assert_rebuild_matches();
}

#[test]
fn an_override_is_refused_for_unknown_blobs_itself_and_a_blob_without_a_thumbnail() {
    let mut e = env();
    tools(&mut e);
    e.write("a.png", &image(1));
    e.write("b.png", &image(2));
    e.write("plain.png", &image(3));
    e.write("notes.txt", b"text has no thumbnail");
    let mut mp3 = b"ID3\x03\x00\x00\x00\x00\x00\x00".to_vec();
    mp3.extend(common::big(1, 4096));
    e.write("song.mp3", &mp3);
    e.verify_extracting(vec![file("a.png"), file("b.png"), file("song.mp3")], thumbnail());
    e.scan(filestore::scan::Operation::Verify, vec![file("plain.png"), file("notes.txt")]);
    let (a, b, plain, song) = (blob_at(&e, "a.png"), blob_at(&e, "b.png"), blob_at(&e, "plain.png"), blob_at(&e, "song.mp3"));
    let notes = blob_at(&e, "notes.txt");
    let unknown = "blob_aaaaaaaaaaaaaaaaaaaaaaaaaa";
    let set = |x: &str, y: &str| semantic::set_thumbnail_override(&e.cat.conn, x, y);

    assert!(matches!(set(unknown, &b), Err(Error::NotFound(m)) if m == unknown));
    assert!(matches!(set(&a, unknown), Err(Error::NotFound(m)) if m == unknown));
    assert!(matches!(semantic::clear_thumbnail_override(&e.cat.conn, unknown), Err(Error::NotFound(_))));
    assert!(matches!(set(&a, &a), Err(Error::Invalid(m)) if m.contains("its own")));
    // Q18: Y has no thumbnail. The prototype refuses, naming the remedy.
    let err = set(&a, &plain).unwrap_err();
    assert!(matches!(&err, Error::Conflict(m) if m.contains("no thumbnail yet") && m.contains("Verify")), "{err}");
    // Y's content gave no image, or is of a format without thumbnails:
    // nothing to show, ever.
    let err = set(&a, &song).unwrap_err();
    assert!(matches!(&err, Error::Conflict(m) if m.contains("found no image")), "{err}");
    let err = set(&a, &notes).unwrap_err();
    assert!(matches!(&err, Error::Conflict(m) if m.contains("makes none of its content (text)")), "{err}");
    assert_eq!(overrides(&e), 0);
    assert!(ops(&e).is_empty(), "a refused operation logs nothing");

    // Once Y has a thumbnail, the override is accepted.
    e.verify_extracting(vec![file("plain.png")], thumbnail());
    set(&a, &plain).unwrap();
    assert_eq!(ops(&e).len(), 1);
    e.assert_rebuild_matches();
}
