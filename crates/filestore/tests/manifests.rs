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

// ----- reading manifests ----------------------------------------------------

use filestore::manifest::{self, RecordQuery};
use filestore::query;

/// The IDs of the records a query returns, and the total.
fn ordinals(e: &Env, id: &str, q: RecordQuery) -> (Vec<i64>, i64) {
    let page = manifest::records(&e.cat.conn, id, &q).unwrap();
    (page.records.iter().map(|r| r.ordinal).collect(), page.total)
}

fn query(path: Option<&str>, equals: Option<&str>, contains: Option<&str>) -> RecordQuery {
    RecordQuery { path: path.map(String::from), equals: equals.map(String::from), contains: contains.map(String::from), ..Default::default() }
}

const LIST: &[u8] = br#"{"name": "crab.mp4", "source": "original", "size": 48213504, "md5": "9e10"}
{"name": "crab.ogv", "source": "derivative", "original": "crab.mp4", "size": 20577311}
{"name": "notes", "source": "original", "size": 1.0, "tags": ["a", "b"], "md5": null}
{"name": "x\u0041", "flag": true, "n": 1}
"#;

#[test]
fn a_path_or_a_blob_leads_to_its_manifests() {
    let e = env();
    e.write("item/files.jsonl", LIST);
    e.write("copy/files.jsonl", LIST);
    e.write("item/plain.txt", b"x");
    e.verify(vec![dir("", None), file_as("item/files.jsonl", vec![builtin("jsonl")])]);
    let by_path = manifest::list(&e.cat.conn, None, Some("item/files.jsonl")).unwrap();
    assert_eq!(by_path.len(), 1);
    let m = &by_path[0];
    assert_eq!((m.kind.as_str(), m.name.as_str(), m.version.as_str(), m.config.as_str(), m.records), ("builtin", "jsonl", "1", "{}", 4));
    assert!(m.id.starts_with("manifest_") && m.converter.is_none());
    // Identical bytes elsewhere are the same Blob, so the same manifest.
    assert_eq!(m.paths, ["copy/files.jsonl", "item/files.jsonl"]);
    assert_eq!(manifest::list(&e.cat.conn, None, Some("copy/files.jsonl")).unwrap()[0].id, m.id);
    assert_eq!(manifest::list(&e.cat.conn, Some(&m.blob), None).unwrap()[0].id, m.id);
    assert_eq!(manifest::detail(&e.cat.conn, &m.id).unwrap().records, 4);
    assert_eq!(manifest::list(&e.cat.conn, None, None).unwrap().len(), 1);
    assert!(manifest::list(&e.cat.conn, None, Some("item/plain.txt")).unwrap().is_empty());
    assert!(matches!(manifest::list(&e.cat.conn, None, Some("item/none")), Err(Error::NotFound(_))));
    assert!(matches!(manifest::list(&e.cat.conn, Some(&m.blob), Some("item/files.jsonl")), Err(Error::Invalid(_))));
    assert!(matches!(manifest::detail(&e.cat.conn, "manifest_unknown"), Err(Error::NotFound(_))));
    // Blob detail and the file view say which manifests the content has.
    let blob = query::blob_detail(&e.cat, &m.blob).unwrap();
    assert_eq!(blob.manifests.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), [m.id.as_str()]);
    let view = query::location_detail(&e.cat, "copy/files.jsonl").unwrap();
    assert_eq!(view.manifests.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), [m.id.as_str()]);
    assert!(query::location_detail(&e.cat, "item/plain.txt").unwrap().manifests.is_empty());
    // A file whose content is ruled out shows none.
    e.write("copy/files.jsonl", b"{\"other\": 1}\n");
    e.scan(Operation::Check, vec![file("copy/files.jsonl")]);
    assert!(query::location_detail(&e.cat, "copy/files.jsonl").unwrap().manifests.is_empty());
    assert!(manifest::list(&e.cat.conn, None, Some("copy/files.jsonl")).unwrap().is_empty());
}

#[test]
fn records_come_in_pages_and_can_be_filtered() {
    let e = env();
    e.write("files.jsonl", LIST);
    e.verify(vec![file_as("files.jsonl", vec![builtin("jsonl")])]);
    let id = manifest::list(&e.cat.conn, None, None).unwrap()[0].id.clone();
    let page = manifest::records(&e.cat.conn, &id, &RecordQuery::default()).unwrap();
    assert_eq!((page.total, page.offset, page.limit, page.records.len()), (4, 0, 100, 4));
    // The record as stored: numbers and keys as the file wrote them.
    assert_eq!(page.records[2].data.as_ref().unwrap().get(), r#"{"name":"notes","source":"original","size":1.0,"tags":["a","b"],"md5":null}"#);
    let paged = RecordQuery { offset: Some(1), limit: Some(2), ..Default::default() };
    assert_eq!(ordinals(&e, &id, paged), (vec![1, 2], 4));
    // Without the data: the records' ordinals and links only.
    let bare = manifest::records(&e.cat.conn, &id, &RecordQuery { data: Some(false), ..Default::default() }).unwrap();
    assert_eq!((bare.total, bare.records.len()), (4, 4));
    assert!(bare.records.iter().all(|r| r.data.is_none()));
    // A path that must exist, JSON null included.
    assert_eq!(ordinals(&e, &id, query(Some("$.md5"), None, None)), (vec![0, 2], 2));
    assert_eq!(ordinals(&e, &id, query(Some("$.tags[1]"), None, None)), (vec![2], 1));
    assert_eq!(ordinals(&e, &id, query(Some("$.nothing"), None, None)), (vec![], 0));
    // Equal to a value of the same JSON type.
    assert_eq!(ordinals(&e, &id, query(Some("$.source"), Some("\"original\""), None)), (vec![0, 2], 2));
    assert_eq!(ordinals(&e, &id, query(Some("$.md5"), Some("null"), None)), (vec![2], 1));
    assert_eq!(ordinals(&e, &id, query(Some("$.size"), Some("1.0"), None)), (vec![2], 1));
    assert_eq!(ordinals(&e, &id, query(Some("$.size"), Some("1"), None)), (vec![], 0), "an integer is not a real");
    assert_eq!(ordinals(&e, &id, query(Some("$.flag"), Some("true"), None)), (vec![3], 1));
    assert_eq!(ordinals(&e, &id, query(Some("$.n"), Some("true"), None)), (vec![], 0), "1 is not true");
    assert_eq!(ordinals(&e, &id, query(Some("$.name"), Some("\"xA\""), None)), (vec![3], 1), "strings unescaped");
    assert_eq!(ordinals(&e, &id, query(Some("$.tags"), Some("[\"a\", \"b\"]"), None)), (vec![2], 1));
    // A substring of the record's text.
    assert_eq!(ordinals(&e, &id, query(None, None, Some("crab.mp4"))), (vec![0, 1], 2));
    assert_eq!(ordinals(&e, &id, query(None, None, Some("CRAB"))), (vec![], 0));
    assert_eq!(ordinals(&e, &id, query(Some("$.original"), None, Some("ogv"))), (vec![1], 1));
    // Refusals.
    for (q, says) in [
        (query(Some("$.files["), None, None), "not a JSON path"),
        (query(Some("files"), None, None), "must start with `$`"),
        (query(None, Some("1"), None), "give `path` too"),
        (query(Some("$.size"), Some("original"), None), "not a JSON value"),
        (RecordQuery { limit: Some(0), ..Default::default() }, "`limit`"),
        (RecordQuery { limit: Some(1001), ..Default::default() }, "`limit`"),
        (RecordQuery { offset: Some(-1), ..Default::default() }, "`offset`"),
    ] {
        let err = manifest::records(&e.cat.conn, &id, &q).unwrap_err();
        assert!(matches!(&err, Error::Invalid(m) if m.contains(says)), "{q:?}: {err}");
    }
    assert!(matches!(manifest::records(&e.cat.conn, "manifest_unknown", &RecordQuery::default()), Err(Error::NotFound(_))));
}

/// `(ordinal, found, value)` of each element a selecting query gives.
fn selected(e: &Env, id: &str, q: RecordQuery) -> Vec<(i64, bool, Option<String>)> {
    let page = manifest::records(&e.cat.conn, id, &q).unwrap();
    assert!(page.records.is_empty(), "no whole records");
    page.values.iter().map(|v| (v.ordinal, v.found, v.value.as_ref().map(|v| v.get().to_string()))).collect()
}

#[test]
fn the_manifest_list_filters_on_paths_as_they_are_shown() {
    let e = env();
    e.write("many/m0001.json", b"{\"n\": 1}");
    std::fs::create_dir_all(e.root.join("x")).unwrap();
    let raw = e.root.join(std::ffi::OsStr::new(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"x/\xff.json")));
    std::fs::write(raw, b"{\"n\": 2}").unwrap();
    e.verify(vec![file_as("many/m0001.json", vec![builtin("json")]), file_as("x/%FF.json", vec![builtin("json")])]);
    let paths = |text: &str| -> Vec<String> {
        let q = manifest::ManifestQuery { q: Some(text.into()), ..Default::default() };
        manifest::page(&e.cat.conn, &q).unwrap().manifests.into_iter().flat_map(|m| m.paths).collect()
    };
    assert_eq!(paths("/many/m0001.json"), ["many/m0001.json"]);
    assert_eq!(paths("%FF"), ["x/%FF.json"]);
    assert_eq!(paths("/x/%FF"), ["x/%FF.json"]);
    assert_eq!(paths("json 1").len(), 2, "the rendering's name and version");
}

#[test]
fn a_query_can_select_one_element_of_each_record() {
    let e = env();
    e.write("files.jsonl", LIST);
    e.verify(vec![file_as("files.jsonl", vec![builtin("jsonl")])]);
    let id = manifest::list(&e.cat.conn, None, None).unwrap()[0].id.clone();
    let select = |path: &str| RecordQuery { select: Some(path.into()), ..Default::default() };
    let some = |t: &str| Some(t.to_string());
    // The element as stored, a JSON null found, and nothing where the
    // path names nothing.
    assert_eq!(
        selected(&e, &id, select("$.md5")),
        [(0, true, some("\"9e10\"")), (1, false, None), (2, true, some("null")), (3, false, None)]
    );
    assert_eq!(selected(&e, &id, select("$.size"))[2], (2, true, some("1.0")));
    assert_eq!(selected(&e, &id, select("$.tags"))[2], (2, true, some("[\"a\",\"b\"]")));
    // With filters and paging, of the records that match.
    let q = RecordQuery { offset: Some(1), limit: Some(1), path: Some("$.md5".into()), ..select("$.name") };
    let page = manifest::records(&e.cat.conn, &id, &q).unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(selected(&e, &id, q), [(2, true, some("\"notes\""))]);
    // Without `select`, no values.
    assert!(manifest::records(&e.cat.conn, &id, &RecordQuery::default()).unwrap().values.is_empty());
    let err = manifest::records(&e.cat.conn, &id, &select("$.files[")).unwrap_err();
    assert!(matches!(&err, Error::Invalid(m) if m.contains("not a JSON path")), "{err}");
}

#[test]
fn nothing_is_added_to_the_manifests_of_a_closed_scan() {
    let e = env();
    e.write("files.jsonl", LINES);
    let out = e.verify(vec![file_as("files.jsonl", vec![builtin("jsonl")])]);
    let c = &e.cat.conn;
    // A manifest of another identity, for a scan that is closed.
    let err = c
        .execute(
            "INSERT INTO manifests (public_id, blob_id, kind, name, version, config, record_count, records_hash,
                                    scan_id, read_id, created_at)
             SELECT 'manifest_x', blob_id, kind, name, version, '{\"x\":1}', 0, records_hash, scan_id, read_id, 0
             FROM manifests WHERE scan_id = ?1",
            [out.scan_id],
        )
        .unwrap_err();
    assert!(err.to_string().contains("scan is not running"), "{err}");
    // A manifest with room for a second record, made under a running scan
    // by hand; once the scan is closed, the record that would fit is
    // refused.
    c.execute("INSERT INTO scans (public_id, operation, targets, requested_at, state) VALUES ('scan_x', 'verify', '[]', 0, 'running')", [])
        .unwrap();
    let running = c.last_insert_rowid();
    c.execute(
        "INSERT INTO manifests (public_id, blob_id, kind, name, version, config, record_count, records_hash,
                                scan_id, read_id, created_at)
         SELECT 'manifest_y', blob_id, kind, name, version, '{\"y\":1}', 2, records_hash, ?1, read_id, 0
         FROM manifests WHERE scan_id = ?2",
        [running, out.scan_id],
    )
    .unwrap();
    let manifest = c.last_insert_rowid();
    c.execute("INSERT INTO manifest_records (manifest_id, ordinal, data) VALUES (?1, 0, jsonb('1'))", [manifest]).unwrap();
    c.execute("UPDATE scans SET state = 'closed', outcome = 'failed', finished_at = 0 WHERE id = ?1", [running]).unwrap();
    let err = c.execute("INSERT INTO manifest_records (manifest_id, ordinal, data) VALUES (?1, 1, jsonb('2'))", [manifest]).unwrap_err();
    assert!(err.to_string().contains("scan is not running"), "{err}");
    assert_eq!(e.count(&format!("SELECT count(*) FROM manifest_records WHERE manifest_id = {manifest}")), 1);
}

#[test]
fn equals_compares_integers_exactly_whatever_their_size() {
    let e = env();
    e.write(
        "n.jsonl",
        b"{\"n\": 123456789012345678901234567890}\n{\"n\": 123456789012345678901234567891}\n{\"n\": 5}\n{\"n\": 1.50}\n{\"n\": -0}\n",
    );
    e.verify(vec![file_as("n.jsonl", vec![builtin("jsonl")])]);
    let id = manifest::list(&e.cat.conn, None, None).unwrap()[0].id.clone();
    let equal = |v: &str| ordinals(&e, &id, query(Some("$.n"), Some(v), None)).0;
    assert_eq!(equal("123456789012345678901234567890"), [0]);
    assert_eq!(equal("123456789012345678901234567891"), [1]);
    assert_eq!(equal("123456789012345678901234567892"), Vec::<i64>::new());
    assert_eq!(equal(" 5 "), [2]);
    assert_eq!(equal("5.0"), Vec::<i64>::new(), "a real is no integer");
    assert_eq!(equal("1.5"), [3], "reals compare as numbers");
    assert_eq!(equal("-0"), [4]);
}
