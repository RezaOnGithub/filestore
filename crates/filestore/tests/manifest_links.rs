//! Link statements that name a manifest (DESIGN.md §12.2–12.4,
//! OPEN_QUESTIONS.md Q12–Q14): `record` and `entry`, statements that are
//! not bundles, bundles with a manifest, and what views show of them.

mod common;

use common::*;
use filestore::bundles::{self, CheckDetail};
use filestore::links::{self, Accepted, Failure, Submission};
use filestore::scan::{self, Operation, ScanRequest};
use filestore::{manifest, query};
use serde_json::{Value, json};

fn submitter() -> Value {
    json!({"name": "test", "version": "1", "configuration": "default"})
}

/// A header naming `manifest`, plus `extra` members.
fn header(manifest: &str, extra: Value) -> Value {
    let mut h = json!({"filestore_links": 1, "manifest": manifest, "submitter": submitter()});
    for (k, v) in extra.as_object().unwrap() {
        h[k] = v.clone();
    }
    h
}

fn text(lines: &[Value]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

fn accept(e: &Env, lines: &[Value]) -> Accepted {
    match links::submit(&e.cat.conn, &text(lines)).unwrap() {
        Submission::Accepted(a) => a,
        Submission::Rejected(r) => panic!("rejected: {}", r.message()),
    }
}

fn reject(e: &Env, lines: &[Value]) -> Vec<Failure> {
    let before = e.count("SELECT count(*) FROM link_statements");
    match links::submit(&e.cat.conn, &text(lines)).unwrap() {
        Submission::Accepted(a) => panic!("accepted: {a:?}"),
        Submission::Rejected(r) => {
            assert_eq!(e.count("SELECT count(*) FROM link_statements"), before, "nothing recorded");
            r.failures
        }
    }
}

/// `(line, reason)` of each failure.
fn reasons(f: &[Failure]) -> Vec<(usize, &str)> {
    f.iter().map(|f| (f.line, f.reason.as_str())).collect()
}

/// The ID of the manifest of the file at `path`.
fn manifest_of(e: &Env, path: &str) -> String {
    let found = manifest::list(&e.cat.conn, None, Some(path)).unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    found[0].id.clone()
}

fn blob_of(e: &Env, path: &str) -> String {
    e.state(path).unwrap().blob.unwrap()
}

/// A video with a JSON sidecar that is a manifest, both verified.
fn sidecar(e: &Env) -> String {
    e.write("v/x.mp4", b"video bytes");
    e.write("v/x.json", br#"{"title": "Crab", "formats": [{"id": "hd", "height": 1080}, {"id": "sd", "height": null}], "chapters": []}"#);
    e.verify(vec![dir("v", None), file_as("v/x.json", vec![builtin("json")])]);
    manifest_of(e, "v/x.json")
}

/// A file list of three records, a manifest, with the files it lists.
fn listed(e: &Env) -> String {
    e.write("item/a.bin", b"a");
    e.write("item/b.bin", b"b");
    e.write("item/files.jsonl", b"{\"name\": \"a.bin\", \"md5\": null}\n{\"name\": \"b.bin\"}\n{\"name\": \"files.jsonl\"}\n");
    e.verify(vec![dir("item", None), file_as("item/files.jsonl", vec![builtin("jsonl")])]);
    manifest_of(e, "item/files.jsonl")
}

#[test]
fn a_sidecar_statement_names_a_manifest_and_is_no_bundle() {
    let e = env();
    let m = sidecar(&e);
    let a = accept(&e, &[header(&m, json!({"base": "v"})), json!({"path": "x.mp4", "entry": "$.formats[0]", "role": "video"})]);
    assert!(!a.bundle);
    let d = links::detail(&e.cat.conn, &a.id).unwrap();
    assert_eq!(d.statement.manifest.as_deref(), Some(m.as_str()));
    assert_eq!(d.lines[0].path, None, "no layout outside a bundle");
    assert_eq!((d.lines[0].record, d.lines[0].entry.as_deref()), (None, Some("$.formats[0]")));
    assert_eq!(d.lines[0].value.as_ref().unwrap().get(), r#"{"id":"hd","height":1080}"#);
    // The video's Blob carries the link, with its manifest and value.
    let video = query::blob_detail(&e.cat, &blob_of(&e, "v/x.mp4")).unwrap();
    assert_eq!(video.links.len(), 1);
    let l = &video.links[0];
    assert_eq!((l.statement.as_str(), l.manifest.as_deref(), l.bundle), (a.id.as_str(), Some(m.as_str()), false));
    assert_eq!(l.value.as_ref().unwrap().get(), r#"{"id":"hd","height":1080}"#);
    let at = query::location_detail(&e.cat, "v/x.mp4").unwrap();
    assert_eq!(at.links[0].link.value.as_ref().unwrap().get(), r#"{"id":"hd","height":1080}"#);
    assert!(!at.links[0].applies, "no bundle applies");
    // The manifest's own Blob is linked to nothing: only lines link.
    assert!(query::blob_detail(&e.cat, &blob_of(&e, "v/x.json")).unwrap().links.is_empty());
    // The history records the statement with its manifest.
    let h = filestore::semantic::history(&e.cat.conn, 1).unwrap();
    assert_eq!(h[0].changes[0]["after"]["manifest"], json!(m));
    e.assert_rebuild_matches();
}

#[test]
fn record_and_entry_follow_the_rules_of_section_12_2() {
    let e = env();
    let m = listed(&e);
    let base = || header(&m, json!({"base": "item"}));
    // A named record must exist; record 2 is the last.
    let f = reject(&e, &[base(), json!({"path": "a.bin", "record": 3})]);
    assert_eq!(reasons(&f), [(2, "unknown_record")]);
    assert!(f[0].message.contains("3 records"), "{}", f[0].message);
    // `entry` without `record` only when the manifest has one record.
    let f = reject(&e, &[base(), json!({"path": "a.bin", "entry": "$.name"})]);
    assert_eq!(reasons(&f), [(2, "invalid")]);
    assert!(f[0].message.contains("this one has 3"), "{}", f[0].message);
    // A named entry must resolve in the actual record.
    let f = reject(&e, &[base(), json!({"path": "a.bin", "record": 1, "entry": "$.md5"}), json!({"path": "b.bin", "record": 0, "entry": "$.name"})]);
    assert_eq!(reasons(&f), [(2, "entry_unresolved")]);
    assert_eq!(f[0].path.as_deref(), Some("a.bin"));
    // A malformed path is invalid, wherever SQLite would stop reading it.
    let f = reject(&e, &[base(), json!({"path": "a.bin", "record": 0, "entry": "$.nothing[x"}), json!({"path": "b.bin", "record": 0, "entry": "name"})]);
    assert_eq!(reasons(&f), [(2, "invalid"), (3, "invalid")]);
    // An unknown manifest.
    let f = reject(&e, &[header("manifest_unknown", json!({"base": "item"})), json!({"path": "a.bin"})]);
    assert_eq!(reasons(&f), [(1, "unknown_manifest")]);
    // Accepted: a record, an entry that is JSON null, one counted from the
    // end, and a line to the manifest as a whole.
    let a = accept(
        &e,
        &[
            base(),
            json!({"path": "a.bin", "record": 0, "entry": "$.md5"}),
            json!({"path": "b.bin", "record": 1}),
            json!({"blob": blob_of(&e, "item/a.bin"), "record": 0, "entry": "$.name", "role": "again"}),
            json!({"path": "files.jsonl", "record": 2, "entry": "$.name"}),
            json!({"blob": blob_of(&e, "item/b.bin")}),
        ],
    );
    let d = links::detail(&e.cat.conn, &a.id).unwrap();
    let shown: Vec<(Option<i64>, Option<&str>, Option<&str>)> =
        d.lines.iter().map(|l| (l.record, l.entry.as_deref(), l.value.as_ref().map(|v| v.get()))).collect();
    assert_eq!(
        shown,
        [
            (Some(0), Some("$.md5"), Some("null")),
            (Some(1), None, Some(r#"{"name":"b.bin"}"#)),
            (Some(0), Some("$.name"), Some("\"a.bin\"")),
            (Some(2), Some("$.name"), Some("\"files.jsonl\"")),
            (None, None, None),
        ]
    );
    e.assert_rebuild_matches();
}

#[test]
fn entry_without_record_needs_a_manifest_of_one_record() {
    let e = env();
    let m = sidecar(&e);
    accept(&e, &[header(&m, json!({})), json!({"path": "v/x.mp4", "entry": "$.formats[#-1].id"})]);
    // A manifest without records has nothing to name.
    e.write("empty.jsonl", b"");
    e.verify(vec![file_as("empty.jsonl", vec![builtin("jsonl")])]);
    let empty = manifest_of(&e, "empty.jsonl");
    let f = reject(&e, &[header(&empty, json!({})), json!({"path": "v/x.mp4", "entry": "$"})]);
    assert_eq!(reasons(&f), [(2, "unknown_record")]);
    let f = reject(&e, &[header(&empty, json!({})), json!({"path": "v/x.mp4", "record": 0})]);
    assert_eq!(reasons(&f), [(2, "unknown_record")]);
    // To the manifest as a whole it may link.
    accept(&e, &[header(&empty, json!({})), json!({"path": "v/x.mp4"})]);
}

#[test]
fn a_value_larger_than_the_limit_is_left_out_of_views() {
    let e = env();
    let long = "x".repeat(manifest::VALUE_LIMIT);
    let doc = json!({"short": "s", "long": long, "nested": {"long": long}, "items": (0..2000).collect::<Vec<i64>>()});
    e.write("big.json", doc.to_string().as_bytes());
    e.write("f.bin", b"f");
    e.verify(vec![file("f.bin"), file_as("big.json", vec![builtin("json")])]);
    let m = manifest_of(&e, "big.json");
    let a = accept(
        &e,
        &[
            header(&m, json!({})),
            json!({"path": "f.bin", "entry": "$.short"}),
            json!({"path": "f.bin", "entry": "$.long"}),
            json!({"path": "f.bin", "entry": "$.nested"}),
            json!({"path": "f.bin", "entry": "$.items"}),
            json!({"path": "f.bin", "entry": "$.items[1999]"}),
            json!({"path": "f.bin", "record": 0}),
        ],
    );
    let d = links::detail(&e.cat.conn, &a.id).unwrap();
    let shown: Vec<(Option<&str>, bool)> = d.lines.iter().map(|l| (l.value.as_ref().map(|v| v.get()), l.value_omitted)).collect();
    assert_eq!(shown, [(Some("\"s\""), false), (None, true), (None, true), (None, true), (Some("1999"), false), (None, true)]);
}

/// Check bundle `stmt` at `base` with a Verify.
fn check(e: &Env, stmt: &str, base: &str) -> CheckDetail {
    let req = ScanRequest { operation: Operation::Verify, targets: vec![dir(base, None)], extractors: vec![], bundle: Some(stmt.into()) };
    let r = scan::submit(&e.cat.conn, &req, None).unwrap();
    scan::run(&e.cat, r.id, &scan::NoHooks).unwrap();
    bundles::check_detail(&e.cat.conn, r.id).unwrap()
}

#[test]
fn a_bundle_without_a_manifest_is_replaced_by_one_that_names_it() {
    let e = env();
    let m = listed(&e);
    // §12.4: frozen right after the download, before any manifest...
    let first = accept(
        &e,
        &[
            json!({"filestore_links": 1, "submitter": submitter(), "base": "item", "bundle": true}),
            json!({"path": "a.bin"}),
            json!({"path": "b.bin"}),
            json!({"path": "files.jsonl"}),
        ],
    );
    let before = check(&e, &first.id, "item");
    // ... then replaced by a bundle that names the file list, its lines
    // pointing at their records.
    let second = accept(
        &e,
        &[
            header(&m, json!({"base": "item", "bundle": true, "replaces": first.id})),
            json!({"path": "a.bin", "record": 0, "role": "original"}),
            json!({"path": "b.bin", "record": 1, "entry": "$.name"}),
            json!({"path": "files.jsonl"}),
        ],
    );
    assert!(second.bundle);
    assert_eq!(second.replaces.as_deref(), Some(first.id.as_str()));
    let old = links::detail(&e.cat.conn, &first.id).unwrap();
    assert_eq!((old.statement.status.as_str(), old.statement.replaced_by.as_deref()), ("superseded", Some(second.id.as_str())));
    let new = links::detail(&e.cat.conn, &second.id).unwrap();
    assert_eq!(new.statement.manifest.as_deref(), Some(m.as_str()));
    // The check reads no manifest records: the same results either way.
    let after = check(&e, &second.id, "item");
    assert_eq!((before.summary.state.as_str(), after.summary.state.as_str()), ("intact", "intact"));
    assert_eq!(before.report, after.report);
    // The file view marks the new bundle's link, which carries its record.
    let at = query::location_detail(&e.cat, "item/a.bin").unwrap();
    assert_eq!(at.links.len(), 1, "only current statements count");
    let l = &at.links[0];
    assert!(l.applies);
    assert_eq!((l.link.statement.as_str(), l.link.record), (second.id.as_str(), Some(0)));
    assert_eq!(l.link.value.as_ref().unwrap().get(), r#"{"name":"a.bin","md5":null}"#);
    e.assert_rebuild_matches();
}

#[test]
fn a_bundle_check_ignores_the_manifest_records() {
    let e = env();
    let m = listed(&e);
    let bundle = accept(
        &e,
        &[
            header(&m, json!({"base": "item", "bundle": true})),
            json!({"path": "a.bin", "record": 0}),
            json!({"path": "b.bin", "record": 1}),
        ],
    );
    // The record that describes b.bin says nothing about what the check
    // finds: an edit of b.bin damages the bundle, and the manifest stays.
    e.write("item/b.bin", b"edited");
    let c = check(&e, &bundle.id, "item");
    assert_eq!(c.summary.state, "damaged");
    assert_eq!(c.summary.counts["added"], 1, "the file list itself is not listed");
    assert_eq!(manifest::detail(&e.cat.conn, &m).unwrap().records, 3);
    e.assert_rebuild_matches();
}

#[test]
fn a_manifest_may_describe_another_manifest() {
    let e = env();
    let list = listed(&e);
    // An index of manifests, itself a manifest, links the file list's Blob.
    e.write("index.jsonl", b"{\"list\": \"item/files.jsonl\"}\n");
    e.verify(vec![file_as("index.jsonl", vec![builtin("jsonl")])]);
    let index = manifest_of(&e, "index.jsonl");
    let a = accept(&e, &[header(&index, json!({})), json!({"path": "item/files.jsonl", "record": 0, "entry": "$.list"})]);
    let listed_blob = query::blob_detail(&e.cat, &blob_of(&e, "item/files.jsonl")).unwrap();
    assert_eq!(listed_blob.manifests[0].id, list);
    assert_eq!(listed_blob.links[0].statement, a.id);
    assert_eq!(listed_blob.links[0].manifest.as_deref(), Some(index.as_str()));
}

#[test]
fn unrelated_statements_about_one_blob_both_stay_current() {
    let e = env();
    let side = sidecar(&e);
    let list = listed(&e);
    let blob = blob_of(&e, "v/x.mp4");
    // Q13: a statement naming only Blob IDs is accepted without consulting
    // evidence, and two unrelated ones linking one Blob coexist.
    let one = accept(&e, &[header(&side, json!({})), json!({"blob": blob, "entry": "$.title"})]);
    let two = accept(&e, &[header(&list, json!({})), json!({"blob": blob, "record": 2})]);
    assert_eq!((one.evaluated_seq, two.evaluated_seq), (None, None));
    let shown: Vec<(String, Option<String>)> =
        query::blob_detail(&e.cat, &blob).unwrap().links.into_iter().map(|l| (l.statement, l.manifest)).collect();
    assert_eq!(shown, [(one.id, Some(side)), (two.id, Some(list))]);
}

/// A manifest of `n` records, each `record(i)`, and a file whose Blob a
/// statement links to every record of it, one line each. Returns the
/// statement and the Blob.
fn every_record_linked(e: &Env, n: usize, record: impl Fn(usize) -> Value) -> (String, String) {
    let text: String = (0..n).map(|i| format!("{}\n", record(i))).collect();
    e.write("list.jsonl", text.as_bytes());
    e.write("f.bin", b"f");
    e.verify(vec![file("f.bin"), file_as("list.jsonl", vec![builtin("jsonl")])]);
    let m = manifest_of(e, "list.jsonl");
    let blob = blob_of(e, "f.bin");
    let mut lines = vec![header(&m, json!({}))];
    lines.extend((0..n).map(|i| json!({"blob": blob, "record": i})));
    (accept(e, &lines).id, blob)
}

/// `(inlined, omitted)`: how many of `values` a view gives, and how many it
/// marks as left out; the inlined ones come first.
fn inlined(values: &[(bool, bool)]) -> (usize, usize) {
    let given = values.iter().take_while(|v| v.0).count();
    assert!(values[given..].iter().all(|v| !v.0), "values given after one left out");
    (given, values.iter().filter(|v| v.1).count())
}

#[test]
fn a_response_inlines_the_values_of_its_first_thousand_links() {
    let e = env();
    let n = manifest::VALUES_PER_RESPONSE + 5;
    let (stmt, blob) = every_record_linked(&e, n, |i| json!({"n": i}));
    let d = links::detail(&e.cat.conn, &stmt).unwrap();
    let shown: Vec<(bool, bool)> = d.lines.iter().map(|l| (l.value.is_some(), l.value_omitted)).collect();
    assert_eq!(inlined(&shown), (manifest::VALUES_PER_RESPONSE, 5));
    assert_eq!(d.lines[999].value.as_ref().unwrap().get(), "{\"n\":999}");
    // Blob detail and the file view are capped the same way.
    let b = query::blob_detail(&e.cat, &blob).unwrap();
    let shown: Vec<(bool, bool)> = b.links.iter().map(|l| (l.value.is_some(), l.value_omitted)).collect();
    assert_eq!(inlined(&shown), (manifest::VALUES_PER_RESPONSE, 5));
    let v = query::location_detail(&e.cat, "f.bin").unwrap();
    let shown: Vec<(bool, bool)> = v.links.iter().map(|l| (l.link.value.is_some(), l.link.value_omitted)).collect();
    assert_eq!(inlined(&shown), (manifest::VALUES_PER_RESPONSE, 5));
}

#[test]
fn a_response_inlines_values_up_to_its_byte_limit() {
    let e = env();
    // Records of 4,000 bytes of JSON text each.
    let (stmt, _) = every_record_linked(&e, 100, |i| json!(format!("{i:03}{}", "x".repeat(3995))));
    let d = links::detail(&e.cat.conn, &stmt).unwrap();
    assert_eq!(d.lines[0].value.as_ref().unwrap().get().len(), 4000);
    let shown: Vec<(bool, bool)> = d.lines.iter().map(|l| (l.value.is_some(), l.value_omitted)).collect();
    let fit = manifest::VALUE_BYTES_PER_RESPONSE / 4000;
    assert_eq!(inlined(&shown), (fit, 100 - fit));
}

/// The paths of each link a record view lists, by statement line.
fn linked_paths(links: &[links::RecordLink]) -> Vec<(i64, Vec<String>)> {
    links.iter().map(|l| (l.ordinal, l.paths.clone())).collect()
}

#[test]
fn a_page_of_records_gives_the_links_that_name_each_record() {
    let e = env();
    let m = listed(&e);
    let all = manifest::RecordQuery::default();
    let page = manifest::records(&e.cat.conn, &m, &all).unwrap();
    assert!(page.records.iter().all(|r| r.links.is_empty() && r.links_total == 0));
    assert!(page.links_to_manifest.is_empty());
    let a = accept(
        &e,
        &[
            header(&m, json!({"base": "item"})),
            json!({"path": "a.bin", "record": 0, "role": "data"}),
            json!({"path": "b.bin", "record": 1, "entry": "$.name"}),
            json!({"path": "files.jsonl"}),
        ],
    );
    // A bundle that names the manifest links b.bin to record 0 as well.
    let bundle = accept(&e, &[header(&m, json!({"base": "item", "bundle": true})), json!({"path": "b.bin", "record": 0})]);
    let page = manifest::records(&e.cat.conn, &m, &all).unwrap();
    let r0 = &page.records[0];
    assert_eq!(linked_paths(&r0.links), [(0, vec!["item/a.bin".to_string()]), (0, vec!["item/b.bin".to_string()])]);
    assert_eq!((r0.links[0].statement.as_str(), r0.links[0].role.as_deref(), r0.links[0].bundle), (a.id.as_str(), Some("data"), false));
    assert_eq!((r0.links[1].statement.as_str(), r0.links[1].path.as_deref(), r0.links[1].bundle), (bundle.id.as_str(), Some("b.bin"), true));
    assert_eq!(r0.links[0].blob, blob_of(&e, "item/a.bin"));
    assert_eq!(r0.links_total, 2);
    let r1 = &page.records[1];
    assert_eq!((r1.links.len(), r1.links[0].entry.as_deref(), r1.links[0].ordinal), (1, Some("$.name"), 1));
    assert!(page.records[2].links.is_empty(), "nothing names the third record");
    // The line to the manifest as a whole names no record.
    assert_eq!(linked_paths(&page.links_to_manifest), [(2, vec!["item/files.jsonl".to_string()])]);
    assert_eq!(page.links_to_manifest_total, 1);
    // A filtered page gives the links of the records on it.
    let q = manifest::RecordQuery { path: Some("$.name".into()), equals: Some("\"b.bin\"".into()), ..Default::default() };
    let page = manifest::records(&e.cat.conn, &m, &q).unwrap();
    assert_eq!((page.records.len(), page.records[0].ordinal, page.records[0].links_total), (1, 1, 1));
    // Only current statements count.
    links::withdraw(&e.cat.conn, &a.id).unwrap();
    let page = manifest::records(&e.cat.conn, &m, &all).unwrap();
    assert_eq!(page.records[0].links.iter().map(|l| l.statement.clone()).collect::<Vec<_>>(), std::slice::from_ref(&bundle.id));
    assert!(page.records[1].links.is_empty() && page.links_to_manifest.is_empty());
}

#[test]
fn an_entry_without_a_record_names_the_only_record_in_its_view() {
    let e = env();
    let m = sidecar(&e);
    accept(&e, &[header(&m, json!({"base": "v"})), json!({"path": "x.mp4", "entry": "$.formats[0]"})]);
    let page = manifest::records(&e.cat.conn, &m, &manifest::RecordQuery::default()).unwrap();
    assert_eq!(linked_paths(&page.records[0].links), [(0, vec!["v/x.mp4".to_string()])]);
    assert!(page.links_to_manifest.is_empty());
}

#[test]
fn a_record_view_lists_its_first_hundred_links_and_counts_them_all() {
    let e = env();
    let m = listed(&e);
    let blob = blob_of(&e, "item/a.bin");
    let n = links::RECORD_LINKS_LIMIT + 3;
    let mut lines = vec![header(&m, json!({}))];
    lines.extend((0..n).map(|i| json!({"blob": blob, "record": 2, "role": format!("r{i}")})));
    lines.extend((0..n).map(|i| json!({"blob": blob, "role": format!("w{i}")})));
    accept(&e, &lines);
    let page = manifest::records(&e.cat.conn, &m, &manifest::RecordQuery::default()).unwrap();
    let r2 = &page.records[2];
    assert_eq!((r2.links.len(), r2.links_total), (links::RECORD_LINKS_LIMIT, n));
    assert_eq!(r2.links[0].role.as_deref(), Some("r0"));
    assert_eq!((page.links_to_manifest.len(), page.links_to_manifest_total), (links::RECORD_LINKS_LIMIT, n));
}
