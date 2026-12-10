//! Manifests rendered by the built-in extractors (DESIGN.md §12.1,
//! OPEN_QUESTIONS.md Q12 and Q17): a Verify request marks a file target as a
//! manifest, the records are admitted with the content result, and a
//! rendering that fails leaves an ordinary Blob with a diagnostic.

mod common;

use std::fs;

use common::*;
use filestore::Error;
use filestore::scan::{self, Operation, ScanRequest, Target};
use serde_json::json;

const LINES: &[u8] = b"{\"name\": \"crab.mp4\", \"size\": 48213504}\n{\"name\": \"crab.ogv\", \"size\": 20577311}\n";

fn submit(e: &Env, operation: Operation, targets: Vec<Target>) -> filestore::Result<scan::ScanRef> {
    scan::submit(&e.cat.conn, &ScanRequest { operation, targets, extractors: Vec::new(), bundle: None }, None)
}

#[test]
fn a_json_lines_file_becomes_a_manifest_with_a_record_per_line() {
    let e = env();
    e.write("item/files.jsonl", LINES);
    e.write("item/crab.mp4", b"video");
    let before = fs::read(e.root.join("item/files.jsonl")).unwrap();
    let out = e.verify(vec![dir("item", None), file_as("item/files.jsonl", vec![builtin("jsonl")])]);
    assert_eq!(out.outcome, "succeeded");
    assert_eq!(out.summary["counts"]["manifests"], 1);
    assert_eq!(e.manifests_at("item/files.jsonl"), [("builtin".into(), "jsonl".into(), "1".into(), "{}".into(), 2)]);
    assert_eq!(
        e.records_at("item/files.jsonl", "builtin", "jsonl"),
        ["{\"name\":\"crab.mp4\",\"size\":48213504}", "{\"name\":\"crab.ogv\",\"size\":20577311}"]
    );
    // Q12: marking a file as a manifest adds no file to the tree and leaves
    // the manifest untouched.
    assert_eq!(fs::read(e.root.join("item/files.jsonl")).unwrap(), before);
    let mut names: Vec<String> = fs::read_dir(e.root.join("item")).unwrap().map(|d| d.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["crab.mp4", "files.jsonl"]);
    // The other file of the directory is not a manifest.
    assert!(e.manifests_at("item/crab.mp4").is_empty());
    // It records the read and the scan that rendered it.
    let (scan, read_ok): (i64, bool) = e
        .cat
        .conn
        .query_row(
            "SELECT m.scan_id, x.recognized_blob_id = m.blob_id AND x.content = 'full_recognition'
             FROM manifests m JOIN read_results x ON x.read_id = m.read_id",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((scan, read_ok), (out.scan_id, true));
    e.assert_rebuild_matches();
}

#[test]
fn a_json_document_is_one_record() {
    let e = env();
    e.write("meta.json", b"{\n  \"title\": \"Crab\",\n  \"files\": [\"crab.mp4\", \"crab.ogv\"]\n}\n");
    e.verify(vec![file_as("meta.json", vec![builtin("json")])]);
    assert_eq!(e.records_at("meta.json", "builtin", "json"), ["{\"title\":\"Crab\",\"files\":[\"crab.mp4\",\"crab.ogv\"]}"]);
    e.assert_rebuild_matches();
}

#[test]
fn one_file_can_be_rendered_more_than_once() {
    let e = env();
    // One line of JSON is both a JSON document and JSON Lines.
    e.write("one.json", b"{\"a\": [1, 2]}\n");
    let out = e.verify(vec![file_as("one.json", vec![builtin("jsonl"), builtin("json")])]);
    assert_eq!(out.summary["counts"]["manifests"], 2);
    let found = e.manifests_at("one.json");
    assert_eq!(found.len(), 2, "{found:?}");
    assert_eq!(e.records_at("one.json", "builtin", "json"), e.records_at("one.json", "builtin", "jsonl"));
    // The scan's policy names both renderings.
    let policy: String = e.cat.conn.query_row("SELECT policy FROM scans WHERE id = ?1", [out.scan_id], |r| r.get(0)).unwrap();
    let policy: serde_json::Value = serde_json::from_str(&policy).unwrap();
    assert_eq!(
        policy["manifests"],
        json!([
            {"kind": "builtin", "name": "json", "version": "1", "config": "{}"},
            {"kind": "builtin", "name": "jsonl", "version": "1", "config": "{}"}
        ])
    );
}

#[test]
fn no_manifest_without_a_request() {
    let e = env();
    e.write("files.jsonl", LINES);
    e.write("meta.json", b"{}");
    e.verify(vec![dir("", None)]);
    assert_eq!(e.count("SELECT count(*) FROM manifests"), 0);
    assert_eq!(e.count("SELECT count(*) FROM manifest_records"), 0);
}

#[test]
fn a_second_verify_stores_nothing_new() {
    let e = env();
    e.write("files.jsonl", LINES);
    let target = || vec![file_as("files.jsonl", vec![builtin("jsonl")])];
    e.verify(target());
    let again = e.verify(target());
    assert_eq!(again.summary["counts"]["manifests"], 0);
    assert_eq!(e.count("SELECT count(*) FROM manifests"), 1);
    assert_eq!(e.count("SELECT count(*) FROM manifest_records"), 2);
    assert!(e.diagnostics(again.scan_id).is_empty(), "{:?}", e.diagnostics(again.scan_id));
    e.assert_rebuild_matches();
}

#[test]
fn identical_content_at_two_paths_is_one_manifest() {
    let e = env();
    e.write("a/files.jsonl", LINES);
    e.write("b/files.jsonl", LINES);
    let out = e.verify(vec![
        file_as("a/files.jsonl", vec![builtin("jsonl")]),
        file_as("b/files.jsonl", vec![builtin("jsonl")]),
    ]);
    assert_eq!(out.summary["counts"]["manifests"], 1);
    assert_eq!(e.count("SELECT count(*) FROM manifests"), 1);
    assert_eq!(e.manifests_at("a/files.jsonl"), e.manifests_at("b/files.jsonl"));
}

#[test]
fn a_manifest_request_applies_where_a_directory_target_reaches_the_file() {
    let e = env();
    e.write("item/files.jsonl", LINES);
    e.write("item/sub/other.txt", b"x");
    // The file target is kept beside the directory that covers it.
    let r = submit(&e, Operation::Verify, vec![dir("", None), file_as("item/files.jsonl", vec![builtin("jsonl")])]).unwrap();
    let targets: String = e.cat.conn.query_row("SELECT targets FROM scans WHERE id = ?1", [r.id], |r| r.get(0)).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&targets).unwrap(),
        json!([{"path": "", "kind": "dir"}, {"path": "item/files.jsonl", "kind": "file", "manifests": [{"extractor": "jsonl", "config": {}}]}])
    );
    let out = scan::run(&e.cat, r.id, &scan::NoHooks).unwrap();
    assert_eq!(out.summary["counts"]["files_verified"], 2, "the file is read once");
    assert_eq!(e.manifests_at("item/files.jsonl").len(), 1);
}

#[test]
fn only_a_verify_of_a_file_renders_a_manifest() {
    let e = env();
    e.write("files.jsonl", LINES);
    for op in [Operation::Check, Operation::Inventory] {
        let err = submit(&e, op, vec![file_as("files.jsonl", vec![builtin("jsonl")])]).unwrap_err();
        assert!(matches!(&err, Error::Invalid(m) if m.contains("only a verify request")), "{err}");
    }
    let err = submit(&e, Operation::Verify, vec![Target { manifests: vec![builtin("jsonl")], ..dir("", None) }]).unwrap_err();
    assert!(matches!(&err, Error::Invalid(m) if m.contains("only a file target")), "{err}");
    // Requests that name no extractor, an unknown one, or a converter
    // badly are refused; an unknown converter is not found.
    let bad = [
        (filestore::manifest::ManifestRequest { extractor: None, converter: None, version: None, config: json!({}) }, "either"),
        (builtin("xml"), "json and jsonl"),
        (builtin("sniff"), "json and jsonl"),
        (filestore::manifest::ManifestRequest { version: Some("1".into()), ..builtin("json") }, "takes no `version`"),
        (filestore::manifest::ManifestRequest { config: json!({"a": 1}), ..builtin("jsonl") }, "takes no configuration"),
        (filestore::manifest::ManifestRequest { version: None, ..converter("ia-files", "1", json!({})) }, "`version` is missing"),
        (converter("ia-files", "1", json!([1])), "JSON object"),
        (
            filestore::manifest::ManifestRequest { extractor: Some("json".into()), ..converter("json", "1", json!({})) },
            "either",
        ),
    ];
    for (req, says) in bad {
        let err = submit(&e, Operation::Verify, vec![file_as("files.jsonl", vec![req.clone()])]).unwrap_err();
        assert!(matches!(&err, Error::Invalid(m) if m.contains(says)), "{req:?}: {err}");
    }
    let err = submit(&e, Operation::Verify, vec![file_as("files.jsonl", vec![converter("ia-files", "1", json!({}))])]).unwrap_err();
    assert!(matches!(&err, Error::NotFound(m) if m.contains("converter ia-files version 1")), "{err}");
    assert_eq!(e.count("SELECT count(*) FROM scans"), 0, "nothing was requested");
}

#[test]
fn requests_for_one_file_are_merged() {
    let e = env();
    e.write("one.json", b"{}");
    let r = submit(
        &e,
        Operation::Verify,
        vec![
            file_as("one.json", vec![builtin("jsonl"), builtin("json"), builtin("jsonl")]),
            file_as("one.json", vec![builtin("json")]),
            file("one.json"),
        ],
    )
    .unwrap();
    let targets: String = e.cat.conn.query_row("SELECT targets FROM scans WHERE id = ?1", [r.id], |r| r.get(0)).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&targets).unwrap(),
        json!([{"path": "one.json", "kind": "file", "manifests": [{"extractor": "json", "config": {}}, {"extractor": "jsonl", "config": {}}]}])
    );
}

/// The one diagnostic of `scan` with `code`.
fn diagnostic(e: &Env, scan: i64, code: &str) -> String {
    let found: Vec<String> = e.diagnostics(scan).into_iter().filter(|d| d.1 == code).map(|d| d.2).collect();
    assert_eq!(found.len(), 1, "{:?}", e.diagnostics(scan));
    found.into_iter().next().unwrap()
}

/// Verify `path` as a manifest of `extractor`; it must fail, leaving an
/// ordinary verified Blob and the request. Returns the diagnostic.
fn fails(e: &Env, path: &str, extractor: &str) -> String {
    let out = e.verify(vec![file_as(path, vec![builtin(extractor)])]);
    assert_eq!(out.outcome, "succeeded", "a failed rendering is no gap");
    assert_eq!(out.summary["counts"]["extractor_failures"], 1);
    assert!(!e.manifests_at(path).iter().any(|m| m.1 == extractor), "{:?}", e.manifests_at(path));
    let st = e.state(path).unwrap();
    assert_eq!((st.content.as_str(), st.verified), ("verified", true), "the content result stands");
    // The request stays the record of the decision, and the failure is
    // recorded under the identity, for the Blob.
    let targets: String = e.cat.conn.query_row("SELECT targets FROM scans WHERE id = ?1", [out.scan_id], |r| r.get(0)).unwrap();
    assert!(targets.contains(&format!("\"extractor\":\"{extractor}\"")), "{targets}");
    let failure: (String, String, String, Option<i64>, String) = e
        .cat
        .conn
        .query_row(
            "SELECT f.extractor, f.version, f.config, f.converter_id, f.code FROM extractor_failures f
             JOIN blobs b ON b.id = f.blob_id WHERE f.scan_id = ?1 AND b.public_id = ?2",
            rusqlite::params![out.scan_id, st.blob.unwrap()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(failure, (extractor.into(), "1".into(), "{}".into(), None, "extractor_failed".into()));
    let message = diagnostic(e, out.scan_id, "extractor_failed");
    assert!(message.starts_with(&format!("{extractor}: no manifest: ")), "{message}");
    message
}

#[test]
fn each_strictness_rule_fails_the_whole_manifest() {
    let e = env();
    let cases: [(&str, &[u8], &str); 6] = [
        ("blank.jsonl", b"{\"a\": 1}\n\n{\"a\": 2}\n", "line 2 is blank"),
        ("bom.jsonl", b"\xEF\xBB\xBF{\"a\": 1}\n", "byte-order mark"),
        ("garbage.jsonl", b"{\"a\": 1}\n{\"a\": 2} trailing\n", "line 2 is not one JSON value: trailing characters"),
        ("notjson.jsonl", b"{\"a\": 1}\nname=crab\n", "line 2 is not one JSON value"),
        ("latin1.jsonl", b"{\"a\": \"caf\xE9\"}\n", "not UTF-8: line 1"),
        ("final.jsonl", b"{\"a\": 1}\n\n", "line 2 is blank"),
    ];
    for (path, bytes, says) in cases {
        e.write(path, bytes);
        let message = fails(&e, path, "jsonl");
        assert!(message.contains(says), "{path}: {message}");
    }
    e.write("two.json", b"{\"a\": 1}\n{\"a\": 2}\n");
    assert!(fails(&e, "two.json", "json").contains("trailing characters"));
    e.write("latin1.json", b"[\"caf\xE9\"]");
    assert!(fails(&e, "latin1.json", "json").contains("not UTF-8"));
    e.assert_rebuild_matches();
}

#[test]
fn an_empty_file_is_a_manifest_of_json_lines_and_not_of_json() {
    let e = env();
    e.write("empty", b"");
    let out = e.verify(vec![file_as("empty", vec![builtin("jsonl")])]);
    assert_eq!(out.summary["counts"]["manifests"], 1);
    assert_eq!(e.manifests_at("empty"), [("builtin".into(), "jsonl".into(), "1".into(), "{}".into(), 0)]);
    assert!(fails(&e, "empty", "json").contains("not one JSON value"));
    assert_eq!(e.manifests_at("empty").len(), 1, "the JSON Lines manifest stays");
}

#[test]
fn a_file_over_the_limit_gives_no_manifest() {
    let mut e = env();
    e.cat.extraction.manifest_limit = 64;
    e.write("small.jsonl", b"[1]\n[2]\n");
    e.write("large.jsonl", "[1]\n".repeat(20).as_bytes());
    e.verify(vec![file_as("small.jsonl", vec![builtin("jsonl")])]);
    assert_eq!(e.manifests_at("small.jsonl").len(), 1);
    let message = fails(&e, "large.jsonl", "jsonl");
    assert!(message.contains("larger than 64 bytes"), "{message}");
}

#[test]
fn a_large_json_lines_file_is_inserted_whole() {
    let e = env();
    let n = 30_000;
    let mut text = String::new();
    for i in 0..n {
        text.push_str(&format!("{{\"n\": {i}, \"name\": \"file-{i:05}.dat\"}}\n"));
    }
    e.write("big.jsonl", text.as_bytes());
    e.verify(vec![file_as("big.jsonl", vec![builtin("jsonl")])]);
    assert_eq!(e.manifests_at("big.jsonl")[0].4, n);
    assert_eq!(e.count("SELECT count(*) FROM manifest_records"), n);
    // Ordinals follow the lines.
    let at = |ordinal: i64| -> i64 {
        e.cat
            .conn
            .query_row("SELECT data ->> '$.n' FROM manifest_records WHERE ordinal = ?1", [ordinal], |r| r.get(0))
            .unwrap()
    };
    for i in [0, 99, 100, 101, 12_345, n - 1] {
        assert_eq!(at(i), i);
    }
    e.assert_rebuild_matches();
}

#[test]
fn manifests_and_their_records_are_closed_evidence() {
    let e = env();
    e.write("files.jsonl", LINES);
    e.verify(vec![file_as("files.jsonl", vec![builtin("jsonl")])]);
    let c = &e.cat.conn;
    for sql in [
        "UPDATE manifests SET record_count = 3",
        "DELETE FROM manifests",
        "UPDATE manifest_records SET data = jsonb('1')",
        "DELETE FROM manifest_records",
        "INSERT INTO manifest_records (manifest_id, ordinal, data) SELECT id, 2, jsonb('1') FROM manifests",
    ] {
        assert!(c.execute(sql, []).is_err(), "{sql} was allowed");
    }
    assert_eq!(e.count("SELECT count(*) FROM manifest_records"), 2);
}

#[test]
fn rebuild_keeps_manifests_as_evidence() {
    let e = env();
    e.write("files.jsonl", LINES);
    e.verify(vec![file_as("files.jsonl", vec![builtin("jsonl")])]);
    filestore::project::rebuild(&e.cat.conn).unwrap();
    assert_eq!(e.count("SELECT count(*) FROM manifests"), 1);
    assert_eq!(e.count("SELECT count(*) FROM manifest_records"), 2);
}
