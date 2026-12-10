//! Converters (DESIGN.md §12.1, OPEN_QUESTIONS.md Q17): registration, a
//! semantic operation that stores a script's text under a name and
//! version, and reading them back.

mod common;

use common::*;
use filestore::converter::{self, Registered};
use filestore::{Error, ledger, semantic};
use serde_json::json;

const SCRIPT: &str = "# /// script\n# dependencies = []\n# ///\nprint('{}')\n";
/// The PEP 723 block that registration asks of a script; shell scripts
/// standing in for converters take it as comments.
const BLOCK: &str = "# /// script\n# dependencies = []\n# ///\n";

#[test]
fn registering_stores_the_text_and_logs_the_operation() {
    let e = env();
    let r = converter::register(&e.cat.conn, "ia-files", "1", SCRIPT).unwrap();
    let op = r.op.clone().expect("an operation");
    assert_eq!((r.name.as_str(), r.version.as_str()), ("ia-files", "1"));
    let d = converter::detail(&e.cat.conn, "ia-files", "1").unwrap();
    assert_eq!(d.script, SCRIPT);
    assert_eq!((d.converter.op.as_str(), d.converter.bytes, d.converter.manifests), (op.as_str(), SCRIPT.len() as i64, 0));
    // History has the operation, with its before and after values.
    let h = semantic::history(&e.cat.conn, 10).unwrap();
    assert_eq!(h.len(), 1);
    assert_eq!((h[0].id.as_str(), h[0].kind.as_str()), (op.as_str(), "register_converter"));
    assert_eq!(
        h[0].changes,
        json!([{"entity": {"converter": "ia-files", "version": "1"}, "before": null, "after": {"bytes": SCRIPT.len(), "lines": 4}}])
    );
    assert!(h[0].summary.contains("ia-files version 1"), "{}", h[0].summary);
}

#[test]
fn the_same_text_again_changes_nothing_and_other_text_is_a_conflict() {
    let e = env();
    converter::register(&e.cat.conn, "ia-files", "1", SCRIPT).unwrap();
    let again = converter::register(&e.cat.conn, "ia-files", "1", SCRIPT).unwrap();
    assert_eq!(again, Registered { name: "ia-files".into(), version: "1".into(), op: None });
    assert_eq!(e.count("SELECT count(*) FROM semantic_ops"), 1, "nothing logged");
    let other = format!("{BLOCK}print('other')\n");
    let err = converter::register(&e.cat.conn, "ia-files", "1", &other).unwrap_err();
    assert!(matches!(&err, Error::Conflict(m) if m.contains("a changed script is a new version")), "{err}");
    // Q17: a changed script is a new version, and the earlier one stays.
    converter::register(&e.cat.conn, "ia-files", "2", &other).unwrap();
    assert_eq!(converter::detail(&e.cat.conn, "ia-files", "1").unwrap().script, SCRIPT);
    let listed: Vec<(String, String)> = converter::list(&e.cat.conn).unwrap().into_iter().map(|c| (c.name, c.version)).collect();
    assert_eq!(listed, [("ia-files".into(), "1".into()), ("ia-files".into(), "2".into())]);
}

#[test]
fn registration_refuses_bad_names_and_scripts() {
    let e = env();
    let refused = |name: &str, version: &str, script: &str, says: &str| {
        let err = converter::register(&e.cat.conn, name, version, script).unwrap_err();
        assert!(matches!(&err, Error::Invalid(m) if m.contains(says)), "{name:?} {version:?}: {err}");
    };
    refused("IA files", "1", SCRIPT, "name is 1 to 64 lowercase");
    refused("", "1", SCRIPT, "name is");
    refused("ia-files", "1.0 beta", SCRIPT, "version is");
    refused("ia-files", "", SCRIPT, "version is");
    refused("ia-files", "1", "", "script is empty");
    refused("ia-files", "1", " \n\t\n", "script is empty");
    refused("ia-files", "1", &"#".repeat(converter::MAX_SCRIPT + 1), "at most 1048576");
    // F4: a script without a PEP 723 `script` block, with a block of
    // another type only, or with one that is not closed.
    refused("ia-files", "1", "print(1)\n", "needs a PEP 723 `# /// script` block");
    refused("ia-files", "1", "# /// pyproject\n# [tool]\n# ///\nprint(1)\n", "no `# /// script` one");
    refused("ia-files", "1", "# /// script\n# dependencies = []\nprint(1)\n", "closing `# ///`");
    let full = format!("{BLOCK}{}", "#".repeat(converter::MAX_SCRIPT - BLOCK.len()));
    converter::register(&e.cat.conn, "ia-files", "1", &full).unwrap();
    assert_eq!(e.count("SELECT count(*) FROM converters"), 1);
    assert_eq!(e.count("SELECT count(*) FROM semantic_ops"), 1);
}

#[test]
fn a_converter_may_share_a_built_in_extractors_name() {
    let e = env();
    converter::register(&e.cat.conn, "json", "1", SCRIPT).unwrap();
    converter::register(&e.cat.conn, "jsonl", "1", SCRIPT).unwrap();
    converter::register(&e.cat.conn, "thumbnail", "1", SCRIPT).unwrap();
    assert_eq!(converter::list(&e.cat.conn).unwrap().len(), 3);
}

#[test]
fn converters_are_immutable_and_retained() {
    let e = env();
    converter::register(&e.cat.conn, "ia-files", "1", SCRIPT).unwrap();
    for sql in ["UPDATE converters SET script = 'x'", "UPDATE converters SET version = '2'", "DELETE FROM converters"] {
        assert!(e.cat.conn.execute(sql, []).is_err(), "{sql} was allowed");
    }
    assert_eq!(converter::detail(&e.cat.conn, "ia-files", "1").unwrap().script, SCRIPT);
    assert!(matches!(converter::detail(&e.cat.conn, "ia-files", "2"), Err(Error::NotFound(_))));
}

#[test]
fn registration_through_the_ledger() {
    let e = env();
    let register = |rid: &str, script: &str| {
        let payload = json!({"name": "ia-files", "version": "1", "script": script});
        ledger::run(&e.cat, Some(rid), "register_converter", &payload, |cat| {
            converter::register(&cat.conn, "ia-files", "1", script)
        })
    };
    let (first, fresh) = register("r-1", SCRIPT).unwrap();
    assert!(fresh);
    assert!(first["op"].is_string());
    // An identical retry returns the recorded result, operation included.
    let (retry, fresh) = register("r-1", SCRIPT).unwrap();
    assert_eq!((retry, fresh), (first, false));
    // The ID reused for another payload is refused.
    assert!(matches!(register("r-1", "print(2)\n"), Err(Error::Conflict(_))));
    assert_eq!(e.count("SELECT count(*) FROM semantic_ops"), 1);
}

// ----- running converters, with a script standing in for `uv` ---------------

/// Register `script`, a shell script under the fake `uv`, as `name` 1.
/// Register `script`, a shell script under the fake `uv`, as `name` 1,
/// after the PEP 723 block registration asks for.
fn add(e: &Env, name: &str, script: &str) {
    converter::register(&e.cat.conn, name, "1", &format!("{BLOCK}{script}")).unwrap();
}

/// A Verify of `path` rendered by converter `name` 1 with `config`.
fn convert(e: &Env, path: &str, name: &str, config: serde_json::Value) -> filestore::scan::RunOutcome {
    e.verify(vec![file_as(path, vec![common::converter(name, "1", config)])])
}

/// The one diagnostic of `scan` with `code`.
fn diagnostic(e: &Env, scan: i64, code: &str) -> String {
    let found: Vec<String> = e.diagnostics(scan).into_iter().filter(|d| d.1 == code).map(|d| d.2).collect();
    assert_eq!(found.len(), 1, "{:?}", e.diagnostics(scan));
    found.into_iter().next().unwrap()
}

/// Prints its argument and the file as a record.
const ECHO: &str = "printf '{\"args\": %s, \"text\": \"%s\"}\\n' \"$(printf '%s' \"$*\" | wc -w)\" \"$(cat /dev/fd/3)\"\nprintf '{\"config\": %s}\\n' \"$1\"\n";

#[test]
fn a_converter_reads_the_file_as_descriptor_3_and_gets_its_configuration() {
    let mut e = env();
    let uv = fake_uv(&mut e);
    add(&e, "echo", ECHO);
    e.write("item/list.txt", b"crab");
    let out = convert(&e, "item/list.txt", "echo", json!({"b": 2, "a": [1]}));
    assert_eq!(out.outcome, "succeeded");
    assert_eq!(out.summary["counts"]["extractor_runs"], 1);
    assert_eq!(out.summary["counts"]["manifests"], 1);
    assert_eq!(
        e.manifests_at("item/list.txt"),
        [("converter".into(), "echo".into(), "1".into(), "{\"a\":[1],\"b\":2}".into(), 2)]
    );
    // One argument, the canonical configuration; the content came from
    // descriptor 3.
    assert_eq!(e.records_at("item/list.txt", "converter", "echo"), ["{\"args\":1,\"text\":\"crab\"}", "{\"config\":{\"a\":[1],\"b\":2}}"]);
    // `uv` prepared the stored text, from the catalog, and named the
    // interpreter, which ran it: never the scanned file.
    let script = e.cat.dir().join("converters/echo/1/echo.py");
    let shown = script.display();
    let calls: Vec<String> = std::fs::read_to_string(uv.join("uv.log")).unwrap().lines().map(String::from).collect();
    assert_eq!(calls, [format!("sync --no-config --quiet --script {shown}"), format!("python find --no-config --script {shown}")]);
    let args: Vec<String> = std::fs::read_to_string(uv.join("python.args")).unwrap().lines().map(String::from).collect();
    assert_eq!(args, [script.to_str().unwrap(), "{\"a\":[1],\"b\":2}"]);
    assert_eq!(std::fs::read_to_string(&script).unwrap(), format!("{BLOCK}{ECHO}"));
    assert!(!calls.iter().chain(&args).any(|a| a.contains("list.txt")), "no path of the file: {calls:?} {args:?}");
    // The manifest leads to the converter's row, and so to its script.
    let row: i64 = e.cat.conn.query_row("SELECT converter_id FROM manifests", [], |r| r.get(0)).unwrap();
    assert_eq!(converter::detail(&e.cat.conn, "echo", "1").unwrap().converter.manifests, 1);
    assert_eq!(row, e.count("SELECT id FROM converters WHERE name = 'echo'"));
    e.assert_rebuild_matches();
}

#[test]
fn the_output_depends_on_the_bytes_not_on_the_name_or_location() {
    let mut e = env();
    fake_uv(&mut e);
    // Prints the file and where it runs: the location must not show.
    add(&e, "where", "printf '{\"text\": \"%s\", \"dir\": \"%s\"}\\n' \"$(cat /dev/fd/3)\" \"$(basename \"$(dirname \"$PWD\")\")\"\n");
    e.write("a/one.txt", b"same");
    e.write("b/c/other.name", b"same");
    e.cat.extraction.skip_existing = false;
    let first = convert(&e, "a/one.txt", "where", json!({}));
    let second = convert(&e, "b/c/other.name", "where", json!({}));
    assert!(e.diagnostics(second.scan_id).is_empty(), "{:?}", e.diagnostics(second.scan_id));
    assert_eq!(second.summary["counts"]["manifests"], 0, "the same records");
    assert_eq!(first.summary["counts"]["manifests"], 1);
    // It ran in a scratch directory under the catalog's `tmp`.
    assert_eq!(e.records_at("a/one.txt", "converter", "where"), ["{\"text\":\"same\",\"dir\":\"tmp\"}"]);
}

#[test]
fn a_converter_that_fails_gives_no_manifest() {
    let mut e = env();
    fake_uv(&mut e);
    add(&e, "fails", "echo '{\"a\": 1}'\necho 'first' >&2\necho 'bad input' >&2\nexit 3\n");
    add(&e, "nonjson", "echo '{\"a\": 1}'\necho 'name=crab'\n");
    add(&e, "blank", "echo '{\"a\": 1}'\necho\necho '{\"a\": 2}'\n");
    e.write("list.txt", b"crab");
    for (name, says) in [
        ("fails", "converter fails 1: no manifest: the converter: exit status 3; standard error: first\nbad input"),
        ("nonjson", "converter nonjson 1: no manifest: its output: line 2 is not one JSON value"),
        ("blank", "converter blank 1: no manifest: its output: line 2 is blank"),
    ] {
        let out = convert(&e, "list.txt", name, json!({}));
        assert_eq!(out.outcome, "succeeded", "no gap");
        let message = diagnostic(&e, out.scan_id, "extractor_failed");
        assert!(message.starts_with(says), "{message}");
        assert!(e.manifests_at("list.txt").is_empty());
        let st = e.state("list.txt").unwrap();
        assert_eq!((st.content.as_str(), st.verified), ("verified", true), "the content result stands");
        // The failure is recorded under the converter.
        let failed: (String, String, i64) = e
            .cat
            .conn
            .query_row(
                "SELECT f.extractor, f.code, f.converter_id FROM extractor_failures f WHERE f.scan_id = ?1",
                [out.scan_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        let row: i64 = e.cat.conn.query_row("SELECT id FROM converters WHERE name = ?1", [name], |r| r.get(0)).unwrap();
        assert_eq!(failed, (name.to_string(), "extractor_failed".to_string(), row));
    }
    e.assert_rebuild_matches();
}

#[test]
fn a_converter_that_prints_nothing_makes_a_manifest_without_records() {
    let mut e = env();
    fake_uv(&mut e);
    add(&e, "quiet", "exit 0\n");
    e.write("list.txt", b"crab");
    convert(&e, "list.txt", "quiet", json!({}));
    assert_eq!(e.manifests_at("list.txt"), [("converter".into(), "quiet".into(), "1".into(), "{}".into(), 0)]);
}

#[test]
fn a_converter_is_stopped_at_its_deadline() {
    let mut e = env();
    fake_uv(&mut e);
    e.cat.extraction.converter_deadline = std::time::Duration::from_millis(300);
    e.cat.extraction.grace = std::time::Duration::from_millis(100);
    add(&e, "slow", "echo '{\"a\": 1}'\nsleep 30\n");
    e.write("list.txt", b"crab");
    let started = std::time::Instant::now();
    let out = convert(&e, "list.txt", "slow", json!({}));
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
    let message = diagnostic(&e, out.scan_id, "extractor_timeout");
    assert_eq!(
        message,
        "converter slow 1: no manifest: the converter was still running at the deadline, 300ms for the whole run, and was killed"
    );
    assert!(e.manifests_at("list.txt").is_empty());
    assert_eq!(e.count("SELECT count(*) FROM extractor_failures WHERE code = 'extractor_timeout'"), 1);
}

#[test]
fn without_uv_there_is_no_manifest_and_the_content_result_stands() {
    let mut e = env();
    e.cat.extraction.uv = e._tmp.path().join("no-such-dir/uv");
    add(&e, "ia-files", "echo '{}'\n");
    e.write("list.txt", b"crab");
    let out = convert(&e, "list.txt", "ia-files", json!({}));
    assert_eq!(out.outcome, "succeeded");
    assert_eq!(diagnostic(&e, out.scan_id, "extractor_tool_missing"), "converter ia-files 1: no manifest: uv is not installed");
    assert!(e.manifests_at("list.txt").is_empty());
    assert_eq!(e.state("list.txt").unwrap().content, "verified");
}

#[test]
fn a_converter_runs_once_per_content_and_a_differing_rerun_is_a_conflict() {
    let mut e = env();
    let uv = fake_uv(&mut e);
    // Counts its runs, and prints the count: another output every time.
    let runs = uv.join("runs");
    add(&e, "counter", &format!("echo run >> '{}'\nprintf '{{\"run\": %s}}\\n' \"$(wc -l < '{}')\"\n", runs.display(), runs.display()));
    e.write("list.txt", b"crab");
    convert(&e, "list.txt", "counter", json!({}));
    // §4.2: skipped once the content has a manifest of this identity.
    let again = convert(&e, "list.txt", "counter", json!({}));
    assert_eq!(again.summary["counts"]["extractor_runs"], 0);
    assert_eq!(std::fs::read_to_string(&runs).unwrap().lines().count(), 1);
    // Another configuration is another identity.
    let other = convert(&e, "list.txt", "counter", json!({"x": 1}));
    assert_eq!((other.summary["counts"]["extractor_runs"].as_i64(), other.summary["counts"]["manifests"].as_i64()), (Some(1), Some(1)));
    // Run again regardless, it renders other records: a conflict that
    // keeps the first manifest.
    e.cat.extraction.skip_existing = false;
    let rerun = convert(&e, "list.txt", "counter", json!({}));
    assert_eq!(
        diagnostic(&e, rerun.scan_id, "extractor_output_conflict"),
        "converter counter 1 rendered other records than in scan #1; keeping the earlier manifest"
    );
    let kept: Vec<String> = e
        .cat
        .conn
        .prepare("SELECT m.config, json(r.data) FROM manifests m JOIN manifest_records r ON r.manifest_id = m.id ORDER BY m.config")
        .unwrap()
        .query_map([], |r| Ok(format!("{} {}", r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(kept, ["{\"x\":1} {\"run\":2}", "{} {\"run\":1}"]);
    assert_eq!(e.count("SELECT count(*) FROM manifests"), 2);
    e.assert_rebuild_matches();
}

#[test]
fn a_converter_named_json_is_not_the_built_in() {
    let mut e = env();
    fake_uv(&mut e);
    add(&e, "json", "echo '{\"by\": \"the converter\"}'\n");
    e.write("doc.json", b"{\"by\": \"the file\"}");
    let out = e.verify(vec![file_as("doc.json", vec![builtin("json"), common::converter("json", "1", json!({}))])]);
    assert_eq!(out.summary["counts"]["manifests"], 2);
    assert_eq!(e.records_at("doc.json", "builtin", "json"), ["{\"by\":\"the file\"}"]);
    assert_eq!(e.records_at("doc.json", "converter", "json"), ["{\"by\":\"the converter\"}"]);
    // Only the converter's manifest names it.
    assert_eq!(e.count("SELECT count(*) FROM manifests WHERE converter_id IS NOT NULL AND name = 'json'"), 1);
    assert_eq!(e.count("SELECT count(*) FROM manifests WHERE kind = 'builtin' AND converter_id IS NULL"), 1);
}

#[test]
fn records_of_two_converters_may_differ_in_shape() {
    let mut e = env();
    fake_uv(&mut e);
    add(&e, "lines", "while read -r l; do printf '\"%s\"\\n' \"$l\"; done < /dev/fd/3\n");
    add(&e, "words", "printf '{\"words\": %s}\\n' \"$(wc -w < /dev/fd/3)\"\n");
    e.write("list.txt", b"crab one\ncrab two\n");
    let out = e.verify(vec![file_as(
        "list.txt",
        vec![common::converter("lines", "1", json!({})), common::converter("words", "1", json!({}))],
    )]);
    assert_eq!(out.summary["counts"]["manifests"], 2);
    assert_eq!(e.records_at("list.txt", "converter", "lines"), ["\"crab one\"", "\"crab two\""]);
    assert_eq!(e.records_at("list.txt", "converter", "words"), ["{\"words\":4}"]);
}

#[test]
fn converters_whose_labels_run_together_keep_their_own_scripts() {
    let mut e = env();
    fake_uv(&mut e);
    // `a-b` version `1` and `a` version `b-1`.
    converter::register(&e.cat.conn, "a-b", "1", &format!("{BLOCK}echo '\"a-b 1\"'\n")).unwrap();
    converter::register(&e.cat.conn, "a", "b-1", &format!("{BLOCK}echo '\"a b-1\"'\n")).unwrap();
    e.write("f.txt", b"bytes");
    let out = e.verify(vec![file_as(
        "f.txt",
        vec![common::converter("a-b", "1", json!({})), common::converter("a", "b-1", json!({}))],
    )]);
    assert_eq!(out.summary["counts"]["manifests"], 2);
    assert_eq!(e.records_at("f.txt", "converter", "a-b"), ["\"a-b 1\""]);
    assert_eq!(e.records_at("f.txt", "converter", "a"), ["\"a b-1\""]);
    let scripts = e.cat.dir().join("converters");
    assert_eq!(std::fs::read_to_string(scripts.join("a-b/1/a-b.py")).unwrap(), format!("{BLOCK}echo '\"a-b 1\"'\n"));
    assert_eq!(std::fs::read_to_string(scripts.join("a/b-1/a.py")).unwrap(), format!("{BLOCK}echo '\"a b-1\"'\n"));
}

#[test]
fn a_request_names_a_registered_version() {
    let mut e = env();
    fake_uv(&mut e);
    add(&e, "ia-files", "echo '{\"v\": 1}'\n");
    converter::register(&e.cat.conn, "ia-files", "2", &format!("{BLOCK}echo '{{\"v\": 2}}'\n")).unwrap();
    e.write("list.txt", b"crab");
    let err = filestore::scan::submit(
        &e.cat.conn,
        &filestore::scan::ScanRequest {
            operation: filestore::scan::Operation::Verify,
            targets: vec![file_as("list.txt", vec![common::converter("ia-files", "3", json!({}))])],
            extractors: Vec::new(),
            bundle: None,
        },
        None,
    )
    .unwrap_err();
    assert!(matches!(&err, Error::NotFound(m) if m.contains("converter ia-files version 3")), "{err}");
    // The version that runs is the one named, not the latest.
    e.verify(vec![file_as("list.txt", vec![common::converter("ia-files", "1", json!({}))])]);
    assert_eq!(e.records_at("list.txt", "converter", "ia-files"), ["{\"v\":1}"]);
}

#[test]
fn a_file_changed_while_the_converter_runs_is_unstable_and_keeps_no_manifest() {
    let mut e = env();
    fake_uv(&mut e);
    e.write("list.txt", b"crab");
    add(&e, "grows", &format!("printf x >> '{}'\necho '{{}}'\n", e.root.join("list.txt").display()));
    let out = convert(&e, "list.txt", "grows", json!({}));
    assert_eq!(out.summary["gaps_by_code"]["unstable"], 1, "{:#}", out.summary);
    assert_eq!(out.summary["counts"]["extractor_runs"], 2, "the retry ran it again");
    assert_eq!(e.count("SELECT count(*) FROM blobs"), 0);
    assert_eq!(e.count("SELECT count(*) FROM manifests"), 0);
    e.assert_rebuild_matches();
}

#[test]
fn a_manifest_is_admitted_with_the_content_whatever_the_location_check_finds() {
    let mut e = env();
    fake_uv(&mut e);
    e.write("d/list.txt", b"crab");
    // The converter moves the directory away: the read recognizes the
    // content, and the location check finds other bytes at the path (§9.3).
    let d = e.root.join("d").display().to_string();
    add(&e, "moves", &format!("mv '{d}' '{d}-moved'\nmkdir '{d}'\nprintf other > '{d}/list.txt'\nprintf '\"%s\"\\n' \"$(cat /dev/fd/3)\"\n"));
    let out = e.scan(filestore::scan::Operation::Verify, vec![file_as("d/list.txt", vec![common::converter("moves", "1", json!({}))])]);
    assert_eq!(out.summary["counts"]["manifests"], 1, "{:#}", out.summary);
    let (location, records): (String, String) = e
        .cat
        .conn
        .query_row(
            "SELECT x.location_check, (SELECT group_concat(json(data)) FROM manifest_records) FROM manifests m
             JOIN read_results x ON x.read_id = m.read_id AND x.recognized_blob_id = m.blob_id",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((location.as_str(), records.as_str()), ("contradicted", "\"crab\""));
    e.assert_rebuild_matches();
}

// ----- the example converter, through the real `uv` -------------------------

const FILES_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<files>
  <file name="crab.mp4" source="original">
    <mtime>1701388800</mtime>
    <size>5</size>
    <md5>9e107d9d372bb6826bd81d3542a419d6</md5>
    <format>MPEG4</format>
  </file>
  <file name="crab.ogv" source="derivative">
    <format>Ogg Video</format>
    <original>crab.mp4</original>
    <size>3</size>
  </file>
  <file name="crab_files.xml" source="original">
    <format>Metadata</format>
  </file>
</files>
"#;

/// Whether `uv` runs here; says so when it does not.
fn uv_present() -> bool {
    let ok = std::process::Command::new("uv").arg("--version").output().is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("skipped: `uv` is not installed");
    }
    ok
}

#[test]
fn the_example_converter_renders_an_archive_org_file_list() {
    if !uv_present() {
        return;
    }
    let mut e = env_named("uv-converters");
    let script = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/converters/ia_files.py")).unwrap();
    converter::register(&e.cat.conn, "ia-files", "1", &script).unwrap();
    e.write("mirror/crab/crab_files.xml", FILES_XML.as_bytes());
    e.write("mirror/crab/crab.mp4", b"video");
    let out = e.verify(vec![dir("mirror/crab", None), file_as("mirror/crab/crab_files.xml", vec![common::converter("ia-files", "1", json!({}))])]);
    assert_eq!(out.outcome, "succeeded", "{:?}", e.diagnostics(out.scan_id));
    assert_eq!(out.summary["counts"]["manifests"], 1, "{:?}", e.diagnostics(out.scan_id));
    assert_eq!(
        e.records_at("mirror/crab/crab_files.xml", "converter", "ia-files"),
        [
            r#"{"name":"crab.mp4","source":"original","format":"MPEG4","mtime":1701388800,"size":5,"md5":"9e107d9d372bb6826bd81d3542a419d6"}"#,
            r#"{"name":"crab.ogv","source":"derivative","format":"Ogg Video","original":"crab.mp4","size":3}"#,
            r#"{"name":"crab_files.xml","source":"original","format":"Metadata"}"#,
        ]
    );
    // The same bytes elsewhere, under another name, render the same records.
    e.cat.extraction.skip_existing = false;
    e.write("elsewhere/list.xml", FILES_XML.as_bytes());
    let again = e.verify(vec![file_as("elsewhere/list.xml", vec![common::converter("ia-files", "1", json!({}))])]);
    assert_eq!(again.summary["counts"]["extractor_runs"], 1);
    assert!(e.diagnostics(again.scan_id).is_empty(), "{:?}", e.diagnostics(again.scan_id));
    // It refuses settings it does not take, and a file that is no list.
    let refused = e.verify(vec![file_as("elsewhere/list.xml", vec![common::converter("ia-files", "1", json!({"x": 1}))])]);
    assert!(diagnostic(&e, refused.scan_id, "extractor_failed").contains("ia_files takes no settings"));
    e.write("other.xml", b"<item><title>Crab</title></item>");
    let other = e.verify(vec![file_as("other.xml", vec![common::converter("ia-files", "1", json!({}))])]);
    assert!(diagnostic(&e, other.scan_id, "extractor_failed").contains("not an Archive.org file list"));
    e.assert_rebuild_matches();
}

// ----- a converter dies with the scanner and at its deadline (real `uv`) ----

/// A process ID written to `file`, waiting up to a minute: preparing a
/// script's environment can take a while the first time.
fn pid_in(file: &std::path::Path) -> Vec<u32> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if let Ok(text) = std::fs::read_to_string(file) {
            let pids: Vec<u32> = text.split_whitespace().filter_map(|w| w.parse().ok()).collect();
            if !pids.is_empty() {
                return pids;
            }
        }
        assert!(std::time::Instant::now() < deadline, "no process ID in {}", file.display());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Whether process `pid` has ended: gone, or a zombie waiting to be
/// reaped by whoever adopted it. Waits up to five seconds for it.
fn ends(pid: u32) -> bool {
    let dead = || match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat.rsplit_once(") ").is_some_and(|(_, rest)| rest.starts_with('Z')),
    };
    (0..500).any(|_| {
        dead() || {
            std::thread::sleep(std::time::Duration::from_millis(10));
            false
        }
    })
}

/// The parent of process `pid`, from `/proc`.
fn parent_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(") ")?.1.split_whitespace().nth(1)?.parse().ok()
}

/// A converter that writes `<pids>` (its own process ID, and with `child`
/// that of a `sleep` it starts, ignoring SIGTERM) and then sleeps.
fn sleeper(pids: &std::path::Path, child: bool) -> String {
    let tmp = pids.with_extension("tmp");
    let start = if child {
        "import signal, subprocess\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\nkid = subprocess.Popen([\"sleep\", \"600\"]).pid\n"
    } else {
        "kid = ''\n"
    };
    format!(
        "# /// script\n# dependencies = []\n# ///\nimport os, time\n{start}\
         with open({tmp:?}, 'w') as f:\n    f.write(f'{{os.getpid()}} {{kid}}')\nos.replace({tmp:?}, {pids:?})\ntime.sleep(600)\n",
        tmp = tmp.display().to_string(),
        pids = pids.display().to_string(),
    )
}

/// Not a test of its own: `a_converter_dies_with_the_scanner` runs it in a
/// separate process, which it then kills.
#[test]
#[ignore = "a helper process for a_converter_dies_with_the_scanner"]
fn helper_scans_with_a_sleeping_converter() {
    let Some(dir) = std::env::var_os("FILESTORE_CONVERTER_HELPER_DIR") else {
        return;
    };
    let e = env_named("uv-death");
    converter::register(&e.cat.conn, "sleeper", "1", &sleeper(&std::path::Path::new(&dir).join("pids"), false)).unwrap();
    e.write("f.txt", b"bytes");
    e.verify(vec![file_as("f.txt", vec![common::converter("sleeper", "1", json!({}))])]);
}

#[test]
fn a_converter_dies_with_the_scanner() {
    if !uv_present() {
        return;
    }
    let tmp = tempfile::Builder::new().prefix("death").tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.local/test-tmp")).unwrap();
    let mut helper = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["helper_scans_with_a_sleeping_converter", "--exact", "--ignored"])
        .env("FILESTORE_CONVERTER_HELPER_DIR", tmp.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = pid_in(&tmp.path().join("pids"))[0];
    // The interpreter is the scanner's own child, not uv's.
    assert_eq!(parent_of(pid), Some(helper.id()), "the converter's parent");
    helper.kill().unwrap();
    helper.wait().unwrap();
    assert!(ends(pid), "the converter {pid} outlived the scanner");
}

#[test]
fn the_deadline_stops_a_converter_and_what_it_started() {
    if !uv_present() {
        return;
    }
    let mut e = env_named("uv-deadline");
    e.cat.extraction.converter_deadline = std::time::Duration::from_secs(5);
    e.cat.extraction.grace = std::time::Duration::from_millis(300);
    let pids = e._tmp.path().join("pids");
    converter::register(&e.cat.conn, "stubborn", "1", &sleeper(&pids, true)).unwrap();
    e.write("f.txt", b"bytes");
    let started = std::time::Instant::now();
    let out = convert(&e, "f.txt", "stubborn", json!({}));
    assert!(started.elapsed() < std::time::Duration::from_secs(20), "{:?}", started.elapsed());
    let message = diagnostic(&e, out.scan_id, "extractor_timeout");
    assert!(message.starts_with("converter stubborn 1: no manifest: the converter was still running at the deadline"), "{message}");
    let found = pid_in(&pids);
    assert_eq!(found.len(), 2, "{found:?}");
    for pid in found {
        assert!(ends(pid), "{pid} survived the deadline");
    }
    assert!(e.manifests_at("f.txt").is_empty());
    assert_eq!(e.state("f.txt").unwrap().content, "verified", "the content result stands");
}

// ----- a cancellation stops a running converter ----------------------------

/// Cancels the scan once `0` exists.
struct CancelWhen(std::path::PathBuf);

impl filestore::scan::Hooks for CancelWhen {
    fn cancelled(&self) -> bool {
        self.0.exists()
    }
}

#[test]
fn a_cancelled_scan_stops_its_running_converter() {
    let mut e = env();
    let uv = fake_uv(&mut e);
    e.cat.extraction.grace = std::time::Duration::from_millis(300);
    let pids = uv.join("pids");
    // It ignores SIGTERM, so the grace period passes; the scan is cancelled
    // once it has written its process ID.
    add(&e, "sleeper", &format!("trap '' TERM\necho $$ > '{}.tmp'\nmv '{}.tmp' '{}'\nsleep 30 & wait\n", pids.display(), pids.display(), pids.display()));
    e.write("a.txt", b"bytes");
    e.write("b.txt", b"more");
    let started = std::time::Instant::now();
    let out = e.scan_with(
        filestore::scan::Operation::Verify,
        vec![dir("", None), file_as("a.txt", vec![common::converter("sleeper", "1", json!({}))])],
        &CancelWhen(pids.clone()),
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
    let pid = pid_in(&pids)[0];
    assert!(ends(pid), "the converter {pid} outlived the cancellation");
    // The content result stands; no manifest, no failure; a diagnostic
    // says why; the scan ends cancelled.
    assert_eq!(e.state("a.txt").unwrap().content, "verified");
    assert!(e.manifests_at("a.txt").is_empty());
    assert_eq!(e.count("SELECT count(*) FROM extractor_failures"), 0);
    assert_eq!(
        diagnostic(&e, out.scan_id, "extractor_cancelled"),
        "converter sleeper 1: no manifest: the converter was stopped: the scan was cancelled"
    );
    assert_eq!(out.summary["counts"]["extractor_failures"], 0);
    assert_eq!(out.summary["cancelled"], true, "{:#}", out.summary);
    assert_eq!(out.outcome, "finished_with_gaps");
    assert!(e.state("b.txt").unwrap().content == "unidentified", "nothing more was read");
    e.assert_rebuild_matches();
}

#[test]
fn a_scan_cancelled_during_its_last_file_ends_cancelled() {
    let mut e = env();
    let uv = fake_uv(&mut e);
    let pids = uv.join("pids");
    add(&e, "sleeper", &format!("echo $$ > '{}.tmp'\nmv '{}.tmp' '{}'\nsleep 30\n", pids.display(), pids.display(), pids.display()));
    e.write("a.txt", b"bytes");
    let out = e.scan_with(
        filestore::scan::Operation::Verify,
        vec![file_as("a.txt", vec![common::converter("sleeper", "1", json!({}))])],
        &CancelWhen(pids.clone()),
    );
    assert!(ends(pid_in(&pids)[0]));
    assert_eq!((out.outcome.as_str(), &out.summary["cancelled"]), ("finished_with_gaps", &json!(true)));
}

#[test]
fn a_converter_runs_only_in_the_environment_uv_prepared_for_it() {
    let mut e = env();
    let uv = fake_uv(&mut e);
    add(&e, "echo", ECHO);
    e.write("list.txt", b"crab");
    // A base interpreter, as `uv python find` names when the script's
    // environment does not exist, and another environment.
    let other = uv.join("other-env");
    std::fs::create_dir_all(other.join("bin")).unwrap();
    std::fs::write(other.join("pyvenv.cfg"), "home = /usr/bin\nprompt = other.py\n").unwrap();
    std::fs::copy(uv.join("python"), other.join("bin/python")).unwrap();
    for (i, python) in [uv.join("python"), other.join("bin/python")].into_iter().enumerate() {
        std::fs::write(uv.join("find.out"), format!("{}\n", python.display())).unwrap();
        e.write("list.txt", format!("crab {i}").as_bytes());
        let out = convert(&e, "list.txt", "echo", json!({}));
        let message = diagnostic(&e, out.scan_id, "extractor_failed");
        assert!(
            message.starts_with(&format!("converter echo 1: no manifest: uv python find named {}, which is not in the environment", python.display())),
            "{message}"
        );
        assert!(!uv.join("python.args").exists(), "the converter ran");
        assert!(e.manifests_at("list.txt").is_empty());
        let failures = e.count(&format!("SELECT count(*) FROM extractor_failures WHERE scan_id = {} AND code = 'extractor_failed'", out.scan_id));
        assert_eq!(failures, 1, "a failure, recorded as one");
    }
}


#[test]
fn one_deadline_covers_preparing_and_running_a_converter() {
    let mut e = env();
    let uv = fake_uv(&mut e);
    e.cat.extraction.converter_deadline = std::time::Duration::from_secs(2);
    e.cat.extraction.grace = std::time::Duration::from_millis(100);
    // Preparing takes most of the deadline; the converter would run on.
    std::fs::write(uv.join("sync.sleep"), "1.5").unwrap();
    add(&e, "slow", "sleep 30\n");
    e.write("list.txt", b"crab");
    let started = std::time::Instant::now();
    let out = convert(&e, "list.txt", "slow", json!({}));
    let took = started.elapsed();
    assert!(
        took >= std::time::Duration::from_millis(1900) && took < std::time::Duration::from_millis(3000),
        "stopped after {took:?}: the deadline covers `uv sync` too"
    );
    let message = diagnostic(&e, out.scan_id, "extractor_timeout");
    assert!(message.starts_with("converter slow 1: no manifest: the converter was still running at the deadline, 2s"), "{message}");
}

#[test]
fn the_interpreter_runs_in_the_scripts_environment() {
    let mut e = env();
    let uv = fake_uv(&mut e);
    add(&e, "echo", ECHO);
    e.write("list.txt", b"crab");
    convert(&e, "list.txt", "echo", json!({"k": 1}));
    let script = e.cat.dir().join("converters/echo/1/echo.py");
    let env_dir = uv.join("env-echo.py");
    let args: Vec<String> = std::fs::read_to_string(uv.join("python.args")).unwrap().lines().map(String::from).collect();
    assert_eq!(args, [script.display().to_string(), "{\"k\":1}".to_string()]);
    let vars: std::collections::HashMap<String, String> = std::fs::read_to_string(uv.join("python.env"))
        .unwrap()
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect();
    assert_eq!(vars["VIRTUAL_ENV"], env_dir.display().to_string());
    assert_eq!(vars["PATH0"], env_dir.join("bin").display().to_string());
    assert_eq!((vars["PYTHONHASHSEED"].as_str(), vars["PYTHONUTF8"].as_str(), vars["PYTHONSAFEPATH"].as_str()), ("0", "1", "1"));
    // A scratch directory of its own under the catalog's `tmp`, removed
    // afterwards.
    let cwd = std::path::PathBuf::from(&vars["PWD"]);
    assert_eq!(cwd.parent().unwrap(), e.cat.dir().join("tmp").canonicalize().unwrap());
    assert!(!cwd.exists());
}

#[test]
fn a_converter_registered_without_a_script_block_says_what_to_do() {
    let mut e = env();
    let uv = fake_uv(&mut e);
    // Registered before registration asked for the block: put in by hand.
    converter::register(&e.cat.conn, "new", "1", SCRIPT).unwrap();
    e.cat
        .conn
        .execute(
            "INSERT INTO converters (name, version, script, semantic_op_id, created_at)
             SELECT 'old', '1', 'echo 1', semantic_op_id, 0 FROM converters WHERE name = 'new'",
            [],
        )
        .unwrap();
    e.write("list.txt", b"crab");
    let out = convert(&e, "list.txt", "old", json!({}));
    let message = diagnostic(&e, out.scan_id, "extractor_failed");
    assert!(message.contains("no usable PEP 723 `# /// script` block") && message.contains("register a new version"), "{message}");
    assert!(!uv.join("uv.log").exists(), "uv did not run");
}
