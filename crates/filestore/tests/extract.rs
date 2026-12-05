//! Extractors: which run, and what a scan records about them.

mod common;

use common::{dir, env};
use filestore::extract::ExtractorRequest;
use filestore::scan::{self, Operation, RunOutcome, ScanRequest};
use filestore::{Error, query};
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
