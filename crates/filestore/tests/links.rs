//! Link statements (DESIGN.md §12.2, §13.6; OPEN_QUESTIONS.md Q13, Q14):
//! validation, path resolution from catalog evidence, all-or-nothing
//! acceptance, immutability, replacement, and withdrawal.

mod common;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;

use common::{Env, big, dir, env, file};
use filestore::links::{self, Accepted, Failure, Submission};
use filestore::scan::Operation;
use filestore::{Error, semantic};
use serde_json::{Value, json};

const BIG: usize = 3 * 1024 * 1024 + 123;

fn submitter() -> Value {
    json!({"name": "test", "version": "1", "configuration": "default"})
}

/// A bundle header with `base`, plus `extra` members.
fn bundle_header(base: &str, extra: Value) -> Value {
    let mut h = json!({"filestore_links": 1, "submitter": submitter(), "base": base, "bundle": true});
    for (k, v) in extra.as_object().unwrap() {
        h[k] = v.clone();
    }
    h
}

/// JSON Lines from values.
fn jsonl(lines: &[Value]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

fn submit(e: &Env, text: &str) -> Submission {
    links::submit(&e.cat.conn, text).unwrap()
}

fn accept(e: &Env, lines: &[Value]) -> Accepted {
    match submit(e, &jsonl(lines)) {
        Submission::Accepted(a) => a,
        Submission::Rejected(r) => panic!("rejected: {}", r.message()),
    }
}

fn reject(e: &Env, text: &str) -> Vec<Failure> {
    rejection(e, text).failures
}

fn rejection(e: &Env, text: &str) -> links::Rejection {
    let before = recorded(e);
    match submit(e, text) {
        Submission::Accepted(a) => panic!("accepted: {a:?}\n{text}"),
        Submission::Rejected(r) => {
            assert_eq!(recorded(e), before, "a rejected statement records nothing");
            assert_eq!(r.failures.len(), r.total.min(links::FAILURES_KEPT));
            r
        }
    }
}

/// (statements, links, semantic operations)
fn recorded(e: &Env) -> (i64, i64, i64) {
    (
        e.count("SELECT count(*) FROM link_statements"),
        e.count("SELECT count(*) FROM manifest_links"),
        e.count("SELECT count(*) FROM semantic_ops"),
    )
}

/// The one failure of a rejection: its line and reason.
fn only(f: &[Failure]) -> (usize, &str) {
    assert_eq!(f.len(), 1, "{f:#?}");
    (f[0].line, f[0].reason.as_str())
}

fn blob(e: &Env, path: &str) -> String {
    e.state(path).unwrap().blob.unwrap()
}

/// A verified directory `d` with three files.
fn verified_dir(e: &Env) {
    e.write("d/a.txt", b"alpha");
    e.write("d/sub/b.txt", b"bravo");
    e.write("d/c.bin", &big(1, BIG));
    e.scan(Operation::Verify, vec![dir("", None)]);
}

#[test]
fn a_bundle_is_declared_from_a_verified_directory() {
    let e = env();
    verified_dir(&e);
    let seq = e.cat.publication_seq().unwrap();
    let a = accept(
        &e,
        &[
            bundle_header("d", json!({})),
            json!({"path": "a.txt", "role": "readme"}),
            json!({"path": "sub/b.txt"}),
            json!({"path": "c.bin"}),
        ],
    );
    assert!(a.id.starts_with("stmt_") && a.op.starts_with("op_"));
    assert_eq!((a.bundle, a.links, a.evaluated_seq), (true, 3, Some(seq)));

    let d = links::detail(&e.cat.conn, &a.id).unwrap();
    let s = &d.statement;
    assert_eq!((s.status.as_str(), s.base.as_deref(), s.bundle, s.links), ("current", Some("d"), true, 3));
    assert_eq!(s.submitter.name, "test");
    assert_eq!(s.op, a.op);
    let lines: Vec<(&str, &str, Option<&str>)> =
        d.lines.iter().map(|l| (l.path.as_deref().unwrap(), l.blob.as_str(), l.role.as_deref())).collect();
    let (ba, bb, bc) = (blob(&e, "d/a.txt"), blob(&e, "d/sub/b.txt"), blob(&e, "d/c.bin"));
    assert_eq!(lines, vec![("a.txt", ba.as_str(), Some("readme")), ("sub/b.txt", bb.as_str(), None), ("c.bin", bc.as_str(), None)]);
    // Each resolved line records the read that verified it and the
    // observation that showed the file unchanged.
    assert!(d.lines.iter().all(|l| l.verified_in_scan == Some(1) && l.observed_in_scan == Some(1)), "{:?}", d.lines);

    let ops = semantic::history(&e.cat.conn, 10).unwrap();
    assert_eq!(ops[0].kind, "submit_link_statement");
    assert_eq!(ops[0].id, a.op);
    assert_eq!(ops[0].changes[0]["entity"], a.id.as_str());
    assert_eq!(ops[0].changes[0]["before"], Value::Null);
    assert_eq!(ops[0].changes[0]["after"]["links"], 3);
    assert_eq!(links::list(&e.cat.conn, false, None).unwrap().len(), 1);
    let id = semantic::blob_id(&e.cat.conn, &ba).unwrap();
    let l = links::links_of_blob(&e.cat.conn, id).unwrap();
    assert_eq!((l.len(), l[0].statement.as_str(), l[0].path.as_deref()), (1, a.id.as_str(), Some("a.txt")));
    // A statement adds nothing to the tree.
    assert_eq!(fs::read_dir(e.root.join("d")).unwrap().count(), 3);
    e.assert_rebuild_matches();
}

#[test]
fn a_bundle_naming_its_blobs_is_accepted_without_consulting_evidence() {
    let e = env();
    verified_dir(&e);
    let (ba, bb) = (blob(&e, "d/a.txt"), blob(&e, "d/sub/b.txt"));
    // The files are gone; the Blobs are taken as stated.
    fs::remove_dir_all(e.root.join("d")).unwrap();
    e.scan(Operation::Inventory, vec![dir("", None)]);
    let a = accept(
        &e,
        &[
            json!({"filestore_links": 1, "submitter": submitter(), "bundle": true}),
            json!({"path": "x/a.txt", "blob": ba}),
            json!({"path": "b.txt", "blob": bb}),
        ],
    );
    assert_eq!(a.evaluated_seq, None, "no path was resolved");
    let d = links::detail(&e.cat.conn, &a.id).unwrap();
    assert_eq!(d.statement.base, None);
    assert_eq!(d.lines[0].path.as_deref(), Some("x/a.txt"), "the path is recorded as layout");
    assert!(d.lines.iter().all(|l| l.verified_in_scan.is_none() && l.observed_in_scan.is_none()));
}

#[test]
fn every_rule_of_the_format_is_enforced() {
    let e = env();
    verified_dir(&e);
    let ba = blob(&e, "d/a.txt");
    let h = |extra: Value| bundle_header("d", extra).to_string();
    let line = |v: Value| v.to_string();
    let a = || line(json!({"path": "a.txt"}));
    // Every failure is on the header, and one of them says `needle`.
    let header_failure = |text: String, needle: &str| -> Failure {
        let f = reject(&e, &text);
        assert!(f.iter().all(|f| f.line == 1), "{f:#?}");
        f.iter().find(|f| f.message.contains(needle)).unwrap_or_else(|| panic!("{needle:?} not in {f:#?}")).clone()
    };

    // The header.
    header_failure(String::new(), "empty");
    header_failure(h(json!({})), "no lines after the header");
    header_failure(format!("{{\n{}", a()), "not JSON");
    header_failure(format!("[1]\n{}", a()), "not a JSON object");
    let mut no_version = bundle_header("d", json!({}));
    no_version.as_object_mut().unwrap().remove("filestore_links");
    header_failure(format!("{no_version}\n{}", a()), "filestore_links");
    header_failure(format!("{}\n{}", h(json!({"filestore_links": 2})), a()), "only format version 1");
    header_failure(format!("{}\n{}", h(json!({"color": "red"})), a()), "unknown header members: color");
    let mut anonymous = bundle_header("d", json!({}));
    anonymous.as_object_mut().unwrap().remove("submitter");
    header_failure(format!("{anonymous}\n{}", a()), "no `submitter`");
    header_failure(format!("{}\n{}", h(json!({"submitter": {"name": "t", "version": "1"}})), a()), "`configuration`");
    header_failure(
        format!("{}\n{}", h(json!({"submitter": {"name": "t", "version": "1", "configuration": "c", "x": 1}})), a()),
        "unknown submitter members: x",
    );
    header_failure(format!("{}\n{}", h(json!({"bundle": "yes"})), a()), "`bundle` must be");
    header_failure(format!("{}\n{}", h(json!({"base": "../d"})), a()), "`base`");
    header_failure(format!("{}\n{}", h(json!({"observed_since": 0})), a()), "observed_since");
    header_failure(format!("{}\n{}", h(json!({"observed_since": "1"})), a()), "observed_since");
    let f = header_failure(format!("{}\n{}", h(json!({"replaces": "stmt_nope"})), a()), "stmt_nope");
    assert_eq!(f.reason, "unknown_statement");
    // A bundle needs `base` when a line gives no Blob.
    let mut no_base = bundle_header("d", json!({}));
    no_base.as_object_mut().unwrap().remove("base");
    header_failure(format!("{no_base}\n{}", a()), "needs a `base`");
    // Q14: a statement that is not a bundle must name a manifest...
    let plain = json!({"filestore_links": 1, "submitter": submitter()});
    header_failure(format!("{plain}\n{}", line(json!({"blob": ba}))), "must name a `manifest`");
    let f = header_failure(format!("{}\n{}", h(json!({"bundle": false})), line(json!({"blob": ba}))), "must name");
    assert_eq!(f.reason, "invalid");
    // ... and a manifest that is named must exist.
    let f = header_failure(format!("{}\n{}", h(json!({"manifest": "man_x"})), a()), "man_x");
    assert_eq!(f.reason, "unknown_manifest");

    // The lines.
    let line_failure = |l: &str, needle: &str| {
        let f = reject(&e, &format!("{}\n{}\n{l}\n", h(json!({})), a()));
        assert_eq!(only(&f), (3, f[0].reason.as_str()), "{l}");
        assert!(f[0].message.contains(needle), "{needle:?} not in {f:#?}");
        f[0].reason.clone()
    };
    line_failure("{", "not JSON");
    line_failure("", "empty");
    line_failure("\"c.bin\"", "not a JSON object");
    line_failure(&line(json!({"path": "c.bin", "size": 3})), "unknown members: size");
    line_failure(&line(json!({"role": "x"})), "by `blob` or by `path`");
    line_failure(&line(json!({"blob": ba})), "every line of a bundle");
    line_failure(&line(json!({"path": "c.bin", "role": ""})), "`role`");
    line_failure(&line(json!({"path": "../c.bin"})), "`path`");
    line_failure(&line(json!({"path": "/c.bin"})), "`path`");
    line_failure(&line(json!({"path": ""})), "not the base itself");
    line_failure(&line(json!({"path": "c.bin", "entry": "$.files[0]"})), "the statement names none");
    line_failure(&line(json!({"path": "c.bin", "record": 0})), "the statement names none");
    line_failure(&line(json!({"role": "x", "path": "a.txt"})), "also on line 2");
    line_failure(&line(json!({"path": "a.txt"})), "a duplicate of line 2");
    // A file of a bundle cannot hold another, whichever line comes first.
    line_failure(&line(json!({"path": "a.txt/x"})), "the path a.txt/x on line 3 lies below the path a.txt on line 2");
    let f = reject(&e, &format!("{}\n{}\n{}\n", h(json!({})), line(json!({"path": "sub/b.txt"})), line(json!({"path": "sub"}))));
    assert_eq!(only(&f), (3, "invalid"));
    assert!(f[0].message.contains("the path sub/b.txt on line 2 lies below the path sub on line 3"), "{f:?}");
    let r = line_failure(&line(json!({"path": "c.bin", "blob": "blob_aaaaaaaaaaaaaaaaaaaaaaaaaa"})), "blob_aaaa");
    assert_eq!(r, "unknown_blob");
    // Outside a bundle a line gives one of `blob` and `path`; this statement
    // also names an unknown manifest.
    let both = format!(
        "{}\n{}\n",
        json!({"filestore_links": 1, "submitter": submitter(), "manifest": "man_x"}),
        line(json!({"blob": ba, "path": "d/a.txt"}))
    );
    let f = reject(&e, &both);
    assert_eq!(f.len(), 2, "{f:#?}");
    assert_eq!((f[1].line, f[1].reason.as_str()), (2, "invalid"));
    assert!(f[1].message.contains("not both"));
}

#[test]
fn a_rejection_lists_every_failing_line_and_records_nothing() {
    let e = env();
    verified_dir(&e);
    let text = jsonl(&[
        bundle_header("d", json!({"colour": 1})),
        json!({"path": "a.txt"}),
        json!({"path": "missing.txt"}),
        json!({"path": "c.bin"}),
        json!({"path": "sub", "role": "dir"}),
        json!({"blob": "blob_aaaaaaaaaaaaaaaaaaaaaaaaaa", "path": "z"}),
        json!({"path": "sub/b.txt", "oops": true}),
    ]);
    let r = rejection(&e, &text);
    let got: Vec<(usize, &str)> = r.failures.iter().map(|f| (f.line, f.reason.as_str())).collect();
    assert_eq!(
        got,
        vec![(1, "invalid"), (3, "location_unknown"), (5, "location_unknown"), (6, "unknown_blob"), (7, "invalid")]
    );
    assert_eq!((r.total, r.lines), (5, 5));
    let msg = r.message();
    assert!(msg.starts_with("the statement was rejected and nothing was recorded; 5 lines failed: line 1: invalid:"), "{msg}");
    assert!(!msg.contains('\n'));
    // One unresolved line is enough to reject the statement (Q13).
    let f = reject(&e, &jsonl(&[bundle_header("d", json!({})), json!({"path": "a.txt"}), json!({"path": "nope.txt"})]));
    assert_eq!(only(&f), (3, "location_unknown"));
}

#[test]
fn paths_resolve_only_to_verified_unchanged_files() {
    let e = env();
    verified_dir(&e);
    e.write("d/new.txt", b"new");
    e.write("d/big2.bin", &big(2, BIG));
    e.scan(Operation::Inventory, vec![dir("", None)]);
    let one = |path: &str, extra: Value| -> Vec<Failure> {
        reject(&e, &jsonl(&[bundle_header("d", extra), json!({"path": path})]))
    };
    let reason = |path: &str| only(&one(path, json!({}))).1.to_string();

    // Not there, or not a file.
    assert_eq!(reason("nothing.txt"), "location_unknown");
    assert_eq!(reason("sub"), "location_unknown");
    // Never verified.
    assert_eq!(reason("new.txt"), "occurrence_unidentified");
    // Replaced by another file after it was verified: a new occurrence.
    fs::remove_file(e.root.join("d/a.txt")).unwrap();
    e.write("d/keep", b"holds the old inode number apart");
    e.write("d/a.txt", b"alpha");
    e.scan(Operation::Inventory, vec![dir("d", None)]);
    assert_eq!(reason("a.txt"), "occurrence_unidentified");
    e.scan(Operation::Verify, vec![file("d/a.txt")]);

    // Q13: a later observation that differs in size or timestamps rejects
    // the path, and a Verify makes it resolve again.
    std::thread::sleep(std::time::Duration::from_millis(10));
    e.write("d/sub/b.txt", b"bravo!");
    e.scan(Operation::Inventory, vec![dir("d", None)]);
    let f = one("sub/b.txt", json!({}));
    assert_eq!(only(&f).1, "modified_since_verification");
    assert!(f[0].message.contains("size"), "{f:?}");
    e.scan(Operation::Verify, vec![file("d/sub/b.txt")]);
    accept(&e, &[bundle_header("d", json!({})), json!({"path": "sub/b.txt"})]);

    // A comparison that ruled out the verified Blob.
    let mut edited = big(1, BIG);
    edited[0] ^= 1;
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("d/c.bin"), &edited).unwrap();
    e.scan(Operation::Check, vec![file("d/c.bin")]);
    assert_eq!(e.state("d/c.bin").unwrap().content, "changed");
    assert_eq!(reason("c.bin"), "content_contradicted");

    // A later read that failed, with the file's metadata unchanged: its
    // directory is not searchable while it is read.
    e.write("d/s/f.txt", b"foxtrot");
    e.scan(Operation::Verify, vec![dir("d/s", None)]);
    let s = e.root.join("d/s");
    fs::set_permissions(&s, fs::Permissions::from_mode(0o600)).unwrap();
    e.scan(Operation::Verify, vec![file("d/s/f.txt")]);
    fs::set_permissions(&s, fs::Permissions::from_mode(0o755)).unwrap();
    let st = e.state("d/s/f.txt").unwrap();
    assert_eq!((st.content.as_str(), st.modified, st.issue.as_deref()), ("verified", false, Some("open_failed")));
    assert_eq!(reason("s/f.txt"), "evidence_unresolved");

    // `observed_since`: the latest observation must be published at or
    // after it. An Inventory is enough to show the file unchanged.
    let next = e.cat.publication_seq().unwrap() + 1;
    let f = one("big2.bin", json!({"observed_since": next}));
    assert_eq!(only(&f).1, "occurrence_unidentified", "the other rules come first");
    let f = one("a.txt", json!({"observed_since": next}));
    assert_eq!(only(&f).1, "observation_too_old");
    e.scan(Operation::Inventory, vec![dir("d", Some(0))]);
    let a = accept(&e, &[bundle_header("d", json!({"observed_since": next})), json!({"path": "a.txt"})]);
    assert_eq!(a.evaluated_seq, Some(next));
    assert_eq!(links::detail(&e.cat.conn, &a.id).unwrap().lines[0].observed_in_scan, Some(e.count("SELECT max(id) FROM scans")));
    e.assert_rebuild_matches();
}

#[test]
fn a_name_that_is_not_utf8_resolves_in_its_text_form() {
    let e = env();
    fs::create_dir(e.root.join("d")).unwrap();
    fs::write(e.root.join("d").join(OsStr::from_bytes(b"caf\xe9.txt")), b"cafe").unwrap();
    e.scan(Operation::Verify, vec![dir("", None)]);
    let a = accept(&e, &[bundle_header("d", json!({})), json!({"path": "caf%E9.txt"})]);
    let d = links::detail(&e.cat.conn, &a.id).unwrap();
    assert_eq!(d.lines[0].path.as_deref(), Some("caf%E9.txt"));
    let verified: String = e
        .cat
        .conn
        .query_row(
            "SELECT b.public_id FROM occurrences o JOIN locations l ON l.id = o.location_id
             JOIN blobs b ON b.id = o.content_blob_id WHERE l.path = ?1",
            [b"d/caf\xe9.txt".as_slice()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(d.lines[0].blob, verified);
}

#[test]
fn replacement_supersedes_once_and_withdrawal_ends_a_statement() {
    let e = env();
    verified_dir(&e);
    let first = accept(&e, &[bundle_header("d", json!({})), json!({"path": "a.txt"})]);
    let second = accept(&e, &[bundle_header("d", json!({"replaces": first.id})), json!({"path": "a.txt"}), json!({"path": "c.bin"})]);
    assert_eq!(second.replaces.as_deref(), Some(first.id.as_str()));
    let ops = semantic::history(&e.cat.conn, 10).unwrap();
    assert_eq!(ops[0].changes[1], json!({"entity": first.id, "before": {"status": "current"}, "after": {"status": "superseded", "superseded_by": second.id}}));
    assert!(ops[0].summary.contains(&format!("replacing {}", first.id)), "{}", ops[0].summary);
    let old = links::detail(&e.cat.conn, &first.id).unwrap().statement;
    assert_eq!((old.status.as_str(), old.replaced_by.as_deref()), ("superseded", Some(second.id.as_str())));
    let current: Vec<String> = links::list(&e.cat.conn, false, None).unwrap().into_iter().map(|s| s.id).collect();
    assert_eq!(current, vec![second.id.clone()]);
    assert_eq!(links::list(&e.cat.conn, true, None).unwrap().len(), 2, "both stay stored");
    let ba = semantic::blob_id(&e.cat.conn, &blob(&e, "d/a.txt")).unwrap();
    let l = links::links_of_blob(&e.cat.conn, ba).unwrap();
    assert_eq!((l.len(), l[0].statement.as_str()), (1, second.id.as_str()), "only current links");

    // Superseded once only.
    let f = reject(&e, &jsonl(&[bundle_header("d", json!({"replaces": first.id})), json!({"path": "a.txt"})]));
    assert_eq!(only(&f), (1, "not_current"));
    // A superseded statement cannot be withdrawn.
    assert!(matches!(links::withdraw(&e.cat.conn, &first.id), Err(Error::Conflict(_))));

    links::withdraw(&e.cat.conn, &second.id).unwrap();
    let ops = semantic::history(&e.cat.conn, 10).unwrap();
    assert_eq!(ops[0].kind, "withdraw_link_statement");
    assert_eq!(ops[0].changes, json!([{"entity": second.id, "before": {"status": "current"}, "after": {"status": "withdrawn"}}]));
    let n = ops.len();
    links::withdraw(&e.cat.conn, &second.id).unwrap();
    assert_eq!(semantic::history(&e.cat.conn, 10).unwrap().len(), n, "withdrawing again logs nothing");
    assert_eq!(links::detail(&e.cat.conn, &second.id).unwrap().statement.status, "withdrawn");
    assert!(links::list(&e.cat.conn, false, None).unwrap().is_empty());
    assert!(links::links_of_blob(&e.cat.conn, ba).unwrap().is_empty());
    // A withdrawn statement cannot be replaced.
    let f = reject(&e, &jsonl(&[bundle_header("d", json!({"replaces": second.id})), json!({"path": "a.txt"})]));
    assert_eq!(only(&f), (1, "not_current"));
    assert!(matches!(links::withdraw(&e.cat.conn, "stmt_nope"), Err(Error::NotFound(_))));
}

#[test]
fn statements_and_links_are_immutable() {
    let e = env();
    verified_dir(&e);
    let a = accept(&e, &[bundle_header("d", json!({})), json!({"path": "a.txt"})]);
    let c = &e.cat.conn;
    for sql in [
        "UPDATE link_statements SET base = X'78'",
        "UPDATE link_statements SET submitter_name = 'other'",
        "UPDATE link_statements SET replaces_statement_id = NULL",
        "DELETE FROM link_statements",
        "UPDATE manifest_links SET role = 'x'",
        "DELETE FROM manifest_links",
        "UPDATE link_statements SET withdrawn_at = NULL",
    ] {
        assert!(c.execute(sql, []).is_err(), "{sql}");
    }
    links::withdraw(c, &a.id).unwrap();
    assert!(c.execute("UPDATE link_statements SET withdrawn_at = 1", []).is_err(), "withdrawn once");
    // A link must fit its statement: a bundle's link has a path.
    let err = c
        .execute(
            "INSERT INTO manifest_links (statement_id, ordinal, blob_id) SELECT id, 9, 1 FROM link_statements",
            [],
        )
        .unwrap_err();
    assert!(err.to_string().contains("fit its statement"), "{err}");
}

#[test]
fn two_unrelated_statements_linking_one_blob_both_stay_current() {
    let e = env();
    verified_dir(&e);
    e.write("e/copy.txt", b"alpha");
    e.scan(Operation::Verify, vec![dir("e", None)]);
    let one = accept(&e, &[bundle_header("d", json!({})), json!({"path": "a.txt"})]);
    let two = accept(&e, &[bundle_header("e", json!({})), json!({"path": "copy.txt", "role": "copy"})]);
    let ba = semantic::blob_id(&e.cat.conn, &blob(&e, "d/a.txt")).unwrap();
    let l = links::links_of_blob(&e.cat.conn, ba).unwrap();
    let got: Vec<(&str, Option<&str>)> = l.iter().map(|l| (l.statement.as_str(), l.path.as_deref())).collect();
    assert_eq!(got, vec![(one.id.as_str(), Some("a.txt")), (two.id.as_str(), Some("copy.txt"))]);
    assert_eq!(links::list(&e.cat.conn, false, None).unwrap().len(), 2);
}

#[test]
fn a_change_of_timestamps_alone_or_unreadable_metadata_rejects_a_path() {
    let e = env();
    e.write("d/m.txt", b"mike");
    e.write("d/c.txt", b"charlie");
    e.write("d/r/n.txt", b"november");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let one = |path: &str| -> Failure {
        let f = reject(&e, &jsonl(&[bundle_header("d", json!({})), json!({"path": path})]));
        assert_eq!(f.len(), 1, "{f:#?}");
        f[0].clone()
    };

    // Q13: the timestamps differ, the size does not.
    let m = e.root.join("d/m.txt");
    let f = fs::File::options().write(true).open(&m).unwrap();
    f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600)).unwrap();
    drop(f);
    fs::set_permissions(e.root.join("d/c.txt"), fs::Permissions::from_mode(0o600)).unwrap();
    e.scan(Operation::Inventory, vec![dir("d", Some(0))]);
    let f = one("m.txt");
    assert_eq!(f.reason, "modified_since_verification");
    assert!(f.message.contains("modification time"), "{f:?}");
    let f = one("c.txt");
    assert_eq!(f.reason, "modified_since_verification", "a chmod changes only the change time");
    assert!(f.message.contains("change time"), "{f:?}");

    // The name is listed, but its metadata cannot be read: a listing that
    // records the entry with an error, published by hand as the scanner
    // records one whose `statx` failed (a race, or a filesystem error).
    let c = &e.cat.conn;
    let (dir_loc, entry_loc, epoch, ino): (i64, i64, i64, i64) = c
        .query_row(
            "SELECT d.location_id, l.id, d.epoch_id, d.ino FROM occurrences d JOIN locations l ON l.parent_id = d.location_id
             WHERE l.path = CAST('d/r/n.txt' AS BLOB) AND d.ended_seq IS NULL",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    c.execute(
        "INSERT INTO scans (public_id, operation, targets, requested_at, state, epoch_id)
         VALUES ('scan_by_hand', 'inventory', '[]', 0, 'running', ?1)",
        [epoch],
    )
    .unwrap();
    let scan = c.last_insert_rowid();
    c.execute(
        "INSERT INTO observations (scan_id, location_id, role, kind, ino, observed_at, event_order)
         VALUES (?1, ?2, 'opened', 'dir', ?3, 0, 1)",
        [scan, dir_loc, ino],
    )
    .unwrap();
    let dir_obs = c.last_insert_rowid();
    c.execute(
        "INSERT INTO enumerations (scan_id, location_id, dir_obs_id, attempt, started_at, start_order)
         VALUES (?1, ?2, ?3, 1, 0, 1)",
        [scan, dir_loc, dir_obs],
    )
    .unwrap();
    let enumeration = c.last_insert_rowid();
    c.execute(
        "INSERT INTO observations (scan_id, location_id, parent_obs_id, role, enumeration_id, error, observed_at, event_order)
         VALUES (?1, ?2, ?3, 'entry', ?4, 'EIO', 0, 2)",
        [scan, entry_loc, dir_obs, enumeration],
    )
    .unwrap();
    c.execute(
        "INSERT INTO enumeration_results (enumeration_id, listing, stability, entries, location_check, finished_at, end_order)
         VALUES (?1, 'complete', 'stable', 1, 'confirmed', 0, 3)",
        [enumeration],
    )
    .unwrap();
    let seq = e.cat.publication_seq().unwrap() + 1;
    c.execute(
        "UPDATE scans SET state = 'closed', outcome = 'succeeded', finished_at = 0, publication_seq = ?2 WHERE id = ?1",
        [scan, seq],
    )
    .unwrap();
    filestore::project::apply_scan(c, scan, seq).unwrap();
    let st = e.state("d/r/n.txt").unwrap();
    assert!(!st.modified && st.issue.is_none(), "{st:?}");
    let meta_issue: Option<String> = c
        .query_row(
            "SELECT o.meta_issue FROM occurrences o JOIN locations l ON l.id = o.location_id
             WHERE l.path = CAST('d/r/n.txt' AS BLOB) AND o.ended_seq IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(meta_issue.as_deref(), Some("EIO"));
    let f = one("r/n.txt");
    assert_eq!(f.reason, "evidence_unresolved");
    assert!(f.message.contains("EIO"), "{f:?}");
    e.assert_rebuild_matches();
}

#[test]
fn a_rejection_keeps_its_first_failures_by_line_and_counts_them_all() {
    let e = env();
    verified_dir(&e);
    // Lines 2 to 1200 name no file there: those failures are found last,
    // when paths are resolved. Lines 1201 to 1500 have an unknown member:
    // those are found first, while the lines are read.
    let mut lines = vec![bundle_header("d", json!({}))];
    for i in 0..1199 {
        lines.push(json!({"path": format!("nothing/{i}")}));
    }
    for i in 0..300 {
        lines.push(json!({"path": format!("odd/{i}"), "colour": "red"}));
    }
    let r = rejection(&e, &jsonl(&lines));
    assert_eq!((r.total, r.lines, r.failures.len()), (1499, 1499, links::FAILURES_KEPT));
    assert_eq!((r.failures[0].line, r.failures[999].line), (2, 1001), "the first by line, whenever found");
    assert!(r.failures.iter().all(|f| f.reason == "location_unknown"));
    let msg = r.message();
    assert!(msg.starts_with("the statement was rejected and nothing was recorded; 1499 lines failed: line 2: location_unknown:"), "{msg}");
    assert!(msg.ends_with("; and 1479 more failures"), "{msg}");
    assert_eq!(msg.matches("location_unknown").count(), links::FAILURES_IN_MESSAGE);
}
