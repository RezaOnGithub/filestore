//! The thumbnail backfill advisor: a Verify that names the thumbnail
//! extractor, for verified content that lacks a thumbnail. Scripts stand in
//! for the tools.

mod common;

use std::fs;

use common::{Env, dir, env, fake_tool_set, fake_tools, fake_tools_in, file, image, png, thumbnail};
use filestore::advise::{self, Action, Suggestion};
use filestore::extract::ExtractorRequest;
use filestore::scan::{self, NoHooks, Operation, Target, TargetKind};
use serde_json::json;

fn backfill(e: &Env) -> Option<Suggestion> {
    advise::suggestions(&e.cat).unwrap().into_iter().find(|s| s.advisor == "thumbnail-backfill")
}

/// The files a suggestion's evidence names, and its targets.
fn proposed(s: &Suggestion) -> (Vec<String>, Vec<Target>) {
    let Action::Scan { operation, targets, extractors } = &s.action else { panic!("{:?}", s.action) };
    assert_eq!(*operation, Operation::Verify);
    assert_eq!(extractors, &vec![ExtractorRequest { name: "thumbnail".into(), config: json!({"size": 256}) }]);
    (s.evidence.iter().map(|e| e.path.clone()).collect(), targets.clone())
}

/// Tools that make a 16×16 thumbnail of anything.
fn working_tools(e: &mut Env) {
    let out = e._tmp.path().join("out.png");
    fs::write(&out, png(16, 16)).unwrap();
    fake_tools(e, &format!("cat {}", out.display()));
}

#[test]
fn nothing_is_proposed_until_thumbnails_are_in_use() {
    let mut e = env();
    working_tools(&mut e);
    e.write("a.png", &image(1));
    e.write("b.png", &image(2));
    e.scan(Operation::Verify, vec![dir("", None)]);
    assert!(backfill(&e).is_none(), "a catalog without thumbnails is not nagged");

    e.verify_extracting(vec![file("a.png")], thumbnail());
    let s = backfill(&e).expect("thumbnails are in use now");
    assert_eq!(proposed(&s).0, vec!["b.png"]);
    assert!(s.title.contains("1 file whose content lacks a thumbnail"), "{}", s.title);
    e.assert_rebuild_matches();
}

#[test]
fn only_verified_files_of_formats_the_extractor_handles_are_proposed() {
    let mut e = env();
    working_tools(&mut e);
    e.write("first.png", &image(1));
    e.verify_extracting(vec![file("first.png")], thumbnail());
    e.write("pics/a.png", &image(2));
    e.write("pics/copy-of-a.png", &image(2));
    e.write("pics/notes.txt", b"plain text has no thumbnail");
    e.write("pics/empty.png", b"");
    e.write("more/b.png", &image(3));
    e.write("more/c.png", &image(4));
    e.write("new/d.png", &image(5));
    e.write("changed/e.png", &image(6));
    e.scan(Operation::Verify, vec![dir("pics", None), dir("more", None), dir("changed", None)]);
    e.scan(Operation::Inventory, vec![dir("", None)]);
    // Touched after it was verified: modified, not verified.
    let f = fs::File::options().write(true).open(e.root.join("changed/e.png")).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
    drop(f);
    e.scan(Operation::Inventory, vec![dir("", None)]);
    assert_eq!(e.state("new/d.png").unwrap().content, "unidentified");
    assert!(e.state("changed/e.png").unwrap().modified);

    let s = backfill(&e).unwrap();
    let (files, targets) = proposed(&s);
    // One file per content; no text, no empty file, nothing unidentified
    // or modified.
    assert_eq!(files, vec!["more/b.png", "more/c.png", "pics/a.png"]);
    // A directory whose every file is proposed is one target; the others
    // are named file by file.
    let dir_target = Target { path: "more".into(), kind: TargetKind::Dir, depth: Some(0) };
    let file_target = Target { path: "pics/a.png".into(), kind: TargetKind::File, depth: None };
    assert_eq!(targets.len(), 2, "{targets:?}");
    assert!(targets.iter().any(|t| t.path == dir_target.path && t.kind == dir_target.kind && t.depth == Some(0)), "{targets:?}");
    assert!(targets.iter().any(|t| t.path == file_target.path && t.kind == file_target.kind), "{targets:?}");
    // Below everything about evidence the user has not seen.
    let all = advise::suggestions(&e.cat).unwrap();
    assert!(all.iter().any(|x| x.advisor == "unidentified-files"));
    assert!(all.iter().filter(|x| x.advisor != s.advisor).all(|x| x.priority < s.priority), "{all:#?}");

    // Verified now: d.png is proposed too.
    e.scan(Operation::Verify, vec![file("new/d.png")]);
    assert!(proposed(&backfill(&e).unwrap()).0.contains(&"new/d.png".to_string()));
    e.assert_rebuild_matches();
}

#[test]
fn a_thumbnail_of_any_version_counts_but_only_under_the_default_settings() {
    let mut e = env();
    working_tools(&mut e);
    e.write("a.png", &image(1));
    e.write("b.png", &image(2));
    e.verify_extracting(vec![file("a.png")], thumbnail());
    e.verify_extracting(vec![file("b.png")], vec![ExtractorRequest { name: "thumbnail".into(), config: json!({"size": 64}) }]);
    // Another build of the tools: every thumbnail made so far is of an
    // earlier version.
    let out = e._tmp.path().join("out.png");
    fake_tools_in(&mut e, "tools-2", "fake-2", &[("magick", &format!("cat {}", out.display()))]);
    e.write("c.png", &image(3));
    e.scan(Operation::Verify, vec![file("c.png")]);

    // a.png's thumbnail is of another version and still counts; b.png has
    // one only at another size.
    assert_eq!(proposed(&backfill(&e).unwrap()).0, vec!["b.png", "c.png"]);
    e.assert_rebuild_matches();
}

#[test]
fn content_whose_last_attempt_failed_with_the_current_tools_is_left_out() {
    let mut e = env();
    working_tools(&mut e);
    e.write("ok.png", &image(1));
    e.write("a.png", &image(2));
    e.write("b.png", &image(3));
    e.verify_extracting(vec![file("ok.png")], thumbnail());
    // A tool that fails on everything, then a tool that is not installed.
    let broken = fake_tools_in(&mut e, "broken", "fake-1", &[("magick", "exit 1")]);
    e.scan(Operation::Verify, vec![file("a.png"), file("b.png")]);
    assert_eq!(proposed(&backfill(&e).unwrap()).0, vec!["a.png", "b.png"]);

    let r = e.verify_extracting(vec![file("a.png"), file("b.png")], thumbnail());
    assert_eq!(r.summary["counts"]["extractor_failures"], 2);
    let changes = e.cat.conn.total_changes();
    assert!(backfill(&e).is_none(), "both failed with the tools as they are");
    assert_eq!(e.cat.conn.total_changes(), changes, "asking the tools for their versions writes nothing");

    // magick goes missing: another identity, so both are proposed again,
    // and fail again.
    e.cat.extraction.magick = broken.join("not-installed");
    let s = backfill(&e).unwrap();
    assert_eq!(proposed(&s).0, vec!["a.png", "b.png"]);
    assert!(s.evidence[0].detail.contains("extractor_failed"), "{:?}", s.evidence);
    let r = scan::run(&e.cat, advise::accept_scan(&e.cat, &s.id).unwrap().id, &NoHooks).unwrap();
    assert_eq!(r.summary["counts"]["extractor_failures"], 2);
    assert!(backfill(&e).is_none());

    // Installing it is another identity again: proposed, and this time made.
    e.write("c.png", &image(4));
    e.scan(Operation::Verify, vec![file("c.png")]);
    let s = backfill(&e).unwrap();
    assert_eq!(proposed(&s).0, vec!["c.png"]);
    assert!(s.uncertainty.contains("Left out: 2 files"), "{}", s.uncertainty);
    working_tools(&mut e);
    let s = backfill(&e).unwrap();
    assert_eq!(proposed(&s).0, vec!["a.png", "b.png", "c.png"]);
    let r = scan::run(&e.cat, advise::accept_scan(&e.cat, &s.id).unwrap().id, &NoHooks).unwrap();
    assert_eq!(r.summary["counts"]["extractor_failures"], 0, "{:#}", r.summary);
    assert!(backfill(&e).is_none());
    e.assert_rebuild_matches();
}

#[test]
fn the_most_recent_attempt_decides() {
    let mut e = env();
    working_tools(&mut e);
    e.write("ok.png", &image(1));
    e.write("a.png", &image(2));
    e.verify_extracting(vec![file("ok.png")], thumbnail());
    let one = fake_tools_in(&mut e, "one", "fake-1", &[("magick", "exit 1")]);
    e.verify_extracting(vec![file("a.png")], thumbnail());
    fake_tools_in(&mut e, "two", "fake-2", &[("magick", "exit 1")]);
    assert!(backfill(&e).is_some(), "it failed with other tools");
    e.verify_extracting(vec![file("a.png")], thumbnail());
    assert!(backfill(&e).is_none(), "and now with these");
    // Back to the first tools: its most recent attempt was with others.
    let x = &mut e.cat.extraction;
    (x.magick, x.pdftoppm, x.ffmpeg, x.ffprobe) = (one.join("magick"), one.join("pdftoppm"), one.join("ffmpeg"), one.join("ffprobe"));
    assert_eq!(proposed(&backfill(&e).unwrap()).0, vec!["a.png"]);
    e.assert_rebuild_matches();
}

#[test]
fn audio_without_a_cover_has_a_result_and_is_not_proposed() {
    let mut e = env();
    let streams = r#"{"streams": [{"index": 0, "codec_type": "audio", "disposition": {"attached_pic": 0}}]}"#;
    fake_tool_set(&mut e, &[("ffprobe", &format!("echo '{streams}'"))]);
    let mut mp3 = b"ID3\x03\x00\x00\x00\x00\x00\x00".to_vec();
    mp3.extend(common::big(1, 4096));
    e.write("song.mp3", &mp3);
    e.write("b.png", &image(2));
    e.scan(Operation::Verify, vec![file("b.png")]);
    e.verify_extracting(vec![file("song.mp3")], thumbnail());
    // Examined, nothing to show: not proposed again.
    assert_eq!(proposed(&backfill(&e).unwrap()).0, vec!["b.png"]);
    e.assert_rebuild_matches();
}

#[test]
fn content_without_a_current_format_is_not_proposed() {
    let mut e = env();
    working_tools(&mut e);
    e.write("ok.png", &image(1));
    e.write("a.png", &image(2));
    e.verify_extracting(vec![file("ok.png")], thumbnail());
    e.scan(Operation::Verify, vec![file("a.png")]);
    assert_eq!(proposed(&backfill(&e).unwrap()).0, vec!["a.png"]);
    // As if a.png had been read by an earlier `sniff` only. Evidence cannot
    // be changed, so the test lifts the guard to fake that.
    e.cat
        .conn
        .execute_batch(
            "DROP TRIGGER derived_metadata_immutable;
             UPDATE derived_metadata SET version = '1' WHERE extractor = 'sniff'
               AND blob_id = (SELECT content_blob_id FROM occurrences o JOIN locations l ON l.id = o.location_id
                              WHERE l.path = CAST('a.png' AS BLOB));",
        )
        .unwrap();
    assert!(backfill(&e).is_none(), "its format is unknown until it is read again");
    e.assert_rebuild_matches();
}

#[test]
fn accepting_queues_a_thumbnail_verify_with_its_provenance() {
    let mut e = env();
    working_tools(&mut e);
    e.write("a.png", &image(1));
    e.write("b.png", &image(2));
    e.verify_extracting(vec![file("a.png")], thumbnail());
    e.scan(Operation::Verify, vec![file("b.png")]);
    let s = backfill(&e).unwrap();

    let r = advise::accept_scan(&e.cat, &s.id).unwrap();
    let (extractors, advisor, accepted): (String, String, String) = e
        .cat
        .conn
        .query_row(
            "SELECT s.extractors, p.advisor, p.suggestion_id FROM scans s JOIN action_provenance p ON p.id = s.provenance_id
             WHERE s.id = ?1",
            [r.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(extractors, r#"[{"name":"thumbnail","config":"{\"size\":256}"}]"#);
    assert_eq!((advisor.as_str(), accepted.as_str()), ("thumbnail-backfill", s.id.as_str()));
    let run = scan::run(&e.cat, r.id, &NoHooks).unwrap();
    assert_eq!(run.summary["counts"]["extractor_runs"], 1);
    assert!(e.state("b.png").unwrap().blob.is_some());
    assert!(backfill(&e).is_none(), "b.png has its thumbnail");
    // A stale suggestion is refused.
    assert!(advise::accept_scan(&e.cat, &s.id).is_err());
    e.assert_rebuild_matches();
}
