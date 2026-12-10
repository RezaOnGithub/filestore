//! Converters (DESIGN.md §12.1, OPEN_QUESTIONS.md Q17): registration, a
//! semantic operation that stores a script's text under a name and
//! version, and reading them back.

mod common;

use common::*;
use filestore::converter::{self, Registered};
use filestore::{Error, ledger, semantic};
use serde_json::json;

const SCRIPT: &str = "# /// script\n# dependencies = []\n# ///\nprint('{}')\n";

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
    let err = converter::register(&e.cat.conn, "ia-files", "1", "print('other')\n").unwrap_err();
    assert!(matches!(&err, Error::Conflict(m) if m.contains("a changed script is a new version")), "{err}");
    // Q17: a changed script is a new version, and the earlier one stays.
    converter::register(&e.cat.conn, "ia-files", "2", "print('other')\n").unwrap();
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
    converter::register(&e.cat.conn, "ia-files", "1", &"#".repeat(converter::MAX_SCRIPT)).unwrap();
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
