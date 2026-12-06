//! A file target of a Check or Verify that names the Blob to compare the
//! file with (DESIGN.md §6.1, `Target::compare_blob`).

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use common::{Env, big, dir, env, file, file_vs};
use filestore::scan::{self, Operation, ScanRequest};
use filestore::{Error, query};

const BIG: usize = 3 * 1024 * 1024 + 123;

/// The comparison of the latest read at `path`: (compared Blob, source).
fn last_comparison(e: &Env, path: &str) -> (Option<String>, Option<String>) {
    e.cat
        .conn
        .query_row(
            "SELECT b.public_id, r.compare_source FROM reads r JOIN locations l ON l.id = r.location_id
             LEFT JOIN blobs b ON b.id = r.compared_blob_id WHERE l.path = ?1 ORDER BY r.id DESC LIMIT 1",
            [path.as_bytes()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

fn blob(e: &Env, path: &str) -> String {
    e.state(path).unwrap().blob.unwrap()
}

/// The latest read event of `path` in its location view.
fn read_event(e: &Env, path: &str) -> String {
    let d = query::location_detail(&e.cat, path).unwrap();
    d.events.iter().find(|ev| ev.kind == "read").unwrap().summary.clone()
}

#[test]
fn a_check_compares_a_moved_file_with_the_requested_blob() {
    let e = env();
    e.write("old/f.bin", &big(1, BIG));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let a = blob(&e, "old/f.bin");
    fs::create_dir(e.root.join("new")).unwrap();
    fs::rename(e.root.join("old/f.bin"), e.root.join("new/f.bin")).unwrap();

    // Without a request, the new path has nothing to compare with.
    let r = e.scan(Operation::Check, vec![file("new/f.bin")]);
    assert_eq!(r.summary["counts"]["no_baseline"], 1);
    assert_eq!(last_comparison(&e, "new/f.bin"), (None, None));

    let r = e.scan(Operation::Check, vec![file_vs("new/f.bin", &a)]);
    assert_eq!(r.summary["counts"]["sample_match"], 1, "{:#}", r.summary);
    assert_eq!(last_comparison(&e, "new/f.bin"), (Some(a.clone()), Some("requested".into())));
    let s = e.state("new/f.bin").unwrap();
    assert_eq!(s.content, "plausible", "a sample match never verifies");
    assert!(!s.verified);
    assert_eq!(s.blob.as_deref(), Some(a.as_str()));
    let ev = read_event(&e, "new/f.bin");
    assert!(ev.contains(&format!("against the requested {a}: match")), "{ev}");
    // The request keeps the comparison Blob.
    let scan = query::scan_detail(&e.cat.conn, r.scan_id).unwrap().scan;
    assert_eq!(scan.targets[0]["compare_blob"], a.as_str());
    e.assert_rebuild_matches();
}

/// Change a file's modification time, not its content.
fn touch(e: &Env, path: &str) {
    let f = fs::File::options().write(true).open(e.root.join(path)).unwrap();
    f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600)).unwrap();
}

#[test]
fn a_wrong_blob_is_ruled_out_without_touching_the_verification() {
    let e = env();
    e.write("x.bin", &big(1, BIG));
    e.write("y.bin", &big(2, BIG));
    e.write("short.bin", &big(3, BIG - 1));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let (x, y, short) = (blob(&e, "x.bin"), blob(&e, "y.bin"), blob(&e, "short.bin"));
    let verified_x = |e: &Env, check: &str| {
        let s = e.state("x.bin").unwrap();
        assert_eq!((s.content.as_str(), s.blob.as_deref(), s.check.as_deref()), ("verified", Some(x.as_str()), Some(check)), "{s:?}");
    };

    // A full read found x here: y is ruled out without a sample, and the
    // read says so.
    let r = e.scan(Operation::Check, vec![file_vs("x.bin", &y)]);
    assert_eq!((r.summary["counts"]["no_baseline"].as_u64(), r.summary["counts"]["bytes_read"].as_u64()), (Some(1), Some(0)));
    assert_eq!(last_comparison(&e, "x.bin"), (Some(y.clone()), Some("contradicted".into())));
    assert!(read_event(&e, "x.bin").contains("the last full read of this file recognized other content"));
    verified_x(&e, "no_baseline");
    // Another size: the size comparison, still without reading content.
    let r = e.scan(Operation::Check, vec![file_vs("x.bin", &short)]);
    assert_eq!((r.summary["counts"]["size_mismatch"].as_u64(), r.summary["counts"]["bytes_read"].as_u64()), (Some(1), Some(0)));
    verified_x(&e, "size_mismatch");
    assert!(read_event(&e, "x.bin").contains(&format!("against {short}, already ruled out here: size differs")));
    // Touched, too, until the next full read: the verification of x stays,
    // shown as modified.
    touch(&e, "x.bin");
    let r = e.scan(Operation::Check, vec![file_vs("x.bin", &y)]);
    assert_eq!(r.summary["counts"]["no_baseline"], 1);
    verified_x(&e, "no_baseline");
    assert!(e.state("x.bin").unwrap().modified);

    // A file never identified is ruled out as the requested Blob.
    e.write("z.bin", &big(4, BIG));
    let r = e.scan(Operation::Check, vec![file_vs("z.bin", &y)]);
    assert_eq!(r.summary["counts"]["sample_mismatch"], 1);
    let s = e.state("z.bin").unwrap();
    assert_eq!((s.content.as_str(), s.blob.as_deref()), ("changed", Some(y.as_str())));
    e.assert_rebuild_matches();
}

#[test]
fn a_blob_other_than_the_last_full_read_is_not_sampled() {
    let e = env();
    // Two contents that differ only between sampled blocks: their sample
    // baselines agree.
    let data = big(5, BIG);
    let mut other = data.clone();
    other[65536 + 10] ^= 0x55;
    e.write("a.bin", &data);
    e.write("b.bin", &other);
    e.scan(Operation::Verify, vec![dir("", None)]);
    let (a, b) = (blob(&e, "a.bin"), blob(&e, "b.bin"));
    assert_ne!(a, b);

    // A sample would match b, but a full read found a here, and until the
    // next one whatever happens to the file's metadata: a touch, a chmod,
    // a new hard link.
    for change in ["none", "touch", "chmod", "link"] {
        match change {
            "touch" => touch(&e, "a.bin"),
            "chmod" => fs::set_permissions(e.root.join("a.bin"), fs::Permissions::from_mode(0o600)).unwrap(),
            "link" => fs::hard_link(e.root.join("a.bin"), e.root.join("a-link.bin")).unwrap(),
            _ => {}
        }
        let r = e.scan(Operation::Check, vec![file_vs("a.bin", &b)]);
        assert_eq!((r.summary["counts"]["no_baseline"].as_u64(), r.summary["counts"]["sample_match"].as_u64()), (Some(1), Some(0)), "{change}");
        let s = e.state("a.bin").unwrap();
        assert_eq!((s.content.as_str(), s.blob.as_deref()), ("verified", Some(a.as_str())), "{change}");
    }
    // Rewritten in place to b's bytes, it is still not compared with b: a
    // Verify says what it holds.
    fs::write(e.root.join("a.bin"), &other).unwrap();
    let r = e.scan(Operation::Check, vec![file_vs("a.bin", &b)]);
    assert_eq!(r.summary["counts"]["no_baseline"], 1);
    e.scan(Operation::Verify, vec![file("a.bin")]);
    assert_eq!(e.state("a.bin").unwrap().blob.as_deref(), Some(b.as_str()));
    e.assert_rebuild_matches();
}

#[test]
fn a_requested_blob_ruled_out_at_the_occurrence_is_not_sampled_again() {
    let e = env();
    let data = big(6, BIG);
    e.write("f.bin", &data);
    e.scan(Operation::Verify, vec![dir("", None)]);
    let a = blob(&e, "f.bin");
    let mut edited = data.clone();
    edited[0] ^= 0xff;
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("f.bin"), &edited).unwrap();
    e.scan(Operation::Check, vec![file("f.bin")]);
    assert_eq!(e.state("f.bin").unwrap().content, "changed");

    // Put the bytes back in place: a sample would match again, but a sample
    // cannot erase a contradiction.
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("f.bin"), &data).unwrap();
    let r = e.scan(Operation::Check, vec![file_vs("f.bin", &a)]);
    assert_eq!(r.summary["counts"]["no_baseline"], 1, "{:#}", r.summary);
    assert_eq!(r.summary["counts"]["sample_match"], 0);
    // The read records, as its source, that the Blob was already ruled out.
    assert_eq!(last_comparison(&e, "f.bin"), (Some(a.clone()), Some("contradicted".into())));
    assert_eq!(e.state("f.bin").unwrap().content, "changed");
    let ev = read_event(&e, "f.bin");
    assert!(ev.contains(&format!("against {a}, already ruled out here")), "{ev}");
    assert!(ev.contains("ruled out the requested content"), "{ev}");

    // Its size is still compared, free and conclusive: with a byte appended,
    // requested or not, the file is a size mismatch, not unresolved.
    let mut grown = data.clone();
    grown.push(0);
    fs::write(e.root.join("f.bin"), &grown).unwrap();
    for target in [file_vs("f.bin", &a), file("f.bin")] {
        let r = e.scan(Operation::Check, vec![target]);
        assert_eq!((r.summary["counts"]["size_mismatch"].as_u64(), r.summary["counts"]["bytes_read"].as_u64()), (Some(1), Some(0)));
        assert_eq!(last_comparison(&e, "f.bin"), (Some(a.clone()), Some("contradicted".into())));
        let s = e.state("f.bin").unwrap();
        assert_eq!((s.content.as_str(), s.check.as_deref()), ("changed", Some("size_mismatch")));
    }
    fs::write(e.root.join("f.bin"), &data).unwrap();

    // Only Verify re-establishes it.
    e.scan(Operation::Verify, vec![file_vs("f.bin", &a)]);
    let s = e.state("f.bin").unwrap();
    assert_eq!((s.content.as_str(), s.blob.as_deref()), ("verified", Some(a.as_str())));
    e.assert_rebuild_matches();
}

#[test]
fn a_verify_reads_the_whole_file_and_records_the_requested_blob() {
    let e = env();
    e.write("p.txt", b"pear");
    e.write("q.txt", b"quince");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let (p, q) = (blob(&e, "p.txt"), blob(&e, "q.txt"));

    let r = e.scan(Operation::Verify, vec![file_vs("p.txt", &p), file_vs("q.txt", &p)]);
    assert_eq!(r.summary["counts"]["files_verified"], 2);
    assert_eq!(last_comparison(&e, "p.txt"), (Some(p.clone()), Some("requested".into())));
    assert_eq!(last_comparison(&e, "q.txt"), (Some(p.clone()), Some("requested".into())));
    // The read says what the file holds; the wrong Blob changes nothing.
    assert_eq!(blob(&e, "q.txt"), q);
    assert_eq!(e.state("q.txt").unwrap().content, "verified");
    assert!(read_event(&e, "p.txt").ends_with(&format!("→ {p}, the requested {p}; location confirmed")));
    let ev = read_event(&e, "q.txt");
    assert!(ev.contains(&format!("→ {q}, not the requested {p}")), "{ev}");

    // A Check reads a small file in full as well: it is verified as what it
    // holds, and a Blob of another size is ruled out without a read.
    let r = e.scan(Operation::Check, vec![file_vs("q.txt", &p)]);
    assert_eq!(r.summary["counts"]["size_mismatch"], 1);
    assert_eq!(e.state("q.txt").unwrap().content, "verified");
    e.write("r.txt", b"pea!");
    let r = e.scan(Operation::Check, vec![file_vs("r.txt", &p)]);
    assert_eq!(r.summary["counts"]["files_verified"], 1, "same size: a full read");
    let s = e.state("r.txt").unwrap();
    assert_eq!(s.content, "verified");
    assert_ne!(s.blob.as_deref(), Some(p.as_str()));
    e.assert_rebuild_matches();
}

#[test]
fn a_comparison_applies_where_a_directory_target_reaches_the_file() {
    let e = env();
    e.write("d/f.bin", &big(7, BIG));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let a = blob(&e, "d/f.bin");
    fs::rename(e.root.join("d/f.bin"), e.root.join("d/g.bin")).unwrap();

    let targets = scan::normalize_targets(&[dir("d", None), file_vs("d/g.bin", &a), file("d/g.bin")]).unwrap();
    assert_eq!(targets.len(), 2, "the file target stays, and stands for its plain twin: {targets:?}");
    assert_eq!(targets[1].compare_blob.as_deref(), Some(a.as_str()));
    let r = e.scan(Operation::Check, targets);
    assert_eq!(r.summary["counts"]["sample_match"], 1, "{:#}", r.summary);
    assert_eq!(e.state("d/g.bin").unwrap().content, "plausible");
    e.assert_rebuild_matches();
}

#[test]
fn invalid_comparison_requests_are_refused() {
    let e = env();
    e.write("a.txt", b"a");
    e.write("b.txt", b"b");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let (a, b) = (blob(&e, "a.txt"), blob(&e, "b.txt"));
    let submit = |operation, targets| {
        scan::submit(&e.cat.conn, &ScanRequest { operation, targets, extractors: vec![], bundle: None }, None)
    };
    let scans = e.count("SELECT count(*) FROM scans");

    let mut on_dir = dir("", None);
    on_dir.compare_blob = Some(a.clone());
    assert!(matches!(submit(Operation::Check, vec![on_dir]), Err(Error::Invalid(m)) if m.contains("only a file target")));
    assert!(matches!(submit(Operation::Inventory, vec![file_vs("a.txt", &a)]), Err(Error::Invalid(m)) if m.contains("inventory")));
    assert!(matches!(
        submit(Operation::Check, vec![file_vs("a.txt", "blob_aaaaaaaaaaaaaaaaaaaaaaaaaa")]),
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        submit(Operation::Check, vec![file_vs("a.txt", &a), file_vs("a.txt", &b)]),
        Err(Error::Invalid(m)) if m.contains("named twice")
    ));
    assert_eq!(e.count("SELECT count(*) FROM scans"), scans, "nothing was queued");
}

#[test]
fn a_contradiction_stands_until_a_verify_whatever_else_is_compared() {
    let e = env();
    let original = big(5, BIG);
    let mut edited = original.clone();
    edited[0] ^= 1;
    // Another content whose samples agree with the edited file.
    let mut lookalike = edited.clone();
    lookalike[65536 + 10] ^= 0x55;
    e.write("f.bin", &original);
    e.write("other/x.bin", &big(9, BIG));
    e.write("other/y.bin", &lookalike);
    e.scan(Operation::Verify, vec![dir("", None)]);
    let (a, x, y) = (blob(&e, "f.bin"), blob(&e, "other/x.bin"), blob(&e, "other/y.bin"));
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("f.bin"), &edited).unwrap();
    e.scan(Operation::Check, vec![file("f.bin")]);
    let changed_a = |e: &Env| {
        let s = e.state("f.bin").unwrap();
        assert_eq!((s.content.as_str(), s.blob.as_deref()), ("changed", Some(a.as_str())), "{s:?}");
    };
    changed_a(&e);

    // Neither a, which a comparison ruled out, nor any other Blob, which
    // the last full read ruled out, is sampled, whatever the bytes.
    for bytes in [&edited, &original] {
        std::thread::sleep(std::time::Duration::from_millis(10));
        fs::write(e.root.join("f.bin"), bytes).unwrap();
        for target in [file_vs("f.bin", &a), file("f.bin"), file_vs("f.bin", &x), file_vs("f.bin", &y)] {
            let r = e.scan(Operation::Check, vec![target]);
            assert_eq!((r.summary["counts"]["no_baseline"].as_u64(), r.summary["counts"]["bytes_read"].as_u64()), (Some(1), Some(0)));
            changed_a(&e);
        }
    }
    e.assert_rebuild_matches();

    // A Verify re-establishes the content and clears what was ruled out.
    e.scan(Operation::Verify, vec![file("f.bin")]);
    let s = e.state("f.bin").unwrap();
    assert_eq!((s.content.as_str(), s.blob.as_deref()), ("verified", Some(a.as_str())));
    assert!(ruled_out(&e, "f.bin").is_empty());
    let r = e.scan(Operation::Check, vec![file_vs("f.bin", &a)]);
    assert_eq!(r.summary["counts"]["sample_match"], 1, "a may be compared again");
    e.assert_rebuild_matches();
}

/// Publish a scan that holds one confirmed sample comparison of the file at
/// `path`, unchanged, with Blob `compared`, result `content`: evidence the
/// scanner itself no longer produces, such as a sample of a Blob it knows
/// to be ruled out. The projection's rules must hold for any evidence.
fn publish_sample(e: &Env, path: &str, compared: &str, content: &str) {
    try_publish_sample(e, path, compared, content).unwrap()
}

/// `publish_sample`, returning what applying the scan to the projection
/// returned.
fn try_publish_sample(e: &Env, path: &str, compared: &str, content: &str) -> filestore::Result<()> {
    let c = &e.cat.conn;
    let (loc, epoch, ino, size, mtime, ctime): (i64, i64, i64, i64, i64, i64) = c
        .query_row(
            "SELECT o.location_id, o.epoch_id, o.ino, o.size, o.mtime_ns, o.ctime_ns
             FROM occurrences o JOIN locations l ON l.id = o.location_id WHERE l.path = ?1 AND o.ended_seq IS NULL",
            [path.as_bytes()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .unwrap();
    c.execute(
        "INSERT INTO scans (public_id, operation, targets, requested_at, state, epoch_id)
         VALUES ('scan_by_hand_' || (SELECT count(*) FROM scans), 'check', '[]', 0, 'running', ?1)",
        [epoch],
    )
    .unwrap();
    let scan = c.last_insert_rowid();
    c.execute(
        "INSERT INTO observations (scan_id, location_id, role, kind, ino, size, mtime_ns, ctime_ns, observed_at, event_order)
         VALUES (?1, ?2, 'opened', 'file', ?3, ?4, ?5, ?6, 0, 1)",
        [scan, loc, ino, size, mtime, ctime],
    )
    .unwrap();
    let obs = c.last_insert_rowid();
    c.execute(
        "INSERT INTO reads (scan_id, location_id, opened_obs_id, attempt, method, compared_blob_id, compare_source,
                            policy_id, started_at, start_order)
         VALUES (?1, ?2, ?3, 1, 'sample', (SELECT id FROM blobs WHERE public_id = ?4), 'requested',
                 (SELECT min(id) FROM sampling_policies), 0, 2)",
        rusqlite::params![scan, loc, obs, compared],
    )
    .unwrap();
    c.execute(
        "INSERT INTO read_results (read_id, content, bytes_read, after_size, after_mtime_ns, after_ctime_ns,
                                   location_check, location_checked_at, finished_at, end_order)
         VALUES (?1, ?2, 0, ?3, ?4, ?5, 'confirmed', 0, 0, 3)",
        rusqlite::params![c.last_insert_rowid(), content, size, mtime, ctime],
    )
    .unwrap();
    let seq: i64 = c.query_row("SELECT coalesce(max(publication_seq), 0) + 1 FROM scans", [], |r| r.get(0)).unwrap();
    c.execute(
        "UPDATE scans SET state = 'closed', outcome = 'succeeded', finished_at = 0, publication_seq = ?2 WHERE id = ?1",
        [scan, seq],
    )
    .unwrap();
    filestore::project::apply_scan(c, scan, seq)
}

#[test]
fn what_is_ruled_out_fails_closed() {
    let e = env();
    e.write("f.bin", &big(1, BIG));
    e.write("x.bin", &big(2, BIG));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let x = blob(&e, "x.bin");
    let c = &e.cat.conn;
    c.execute(
        "UPDATE occurrences SET ruled_out = 'not JSON'
         WHERE location_id = (SELECT id FROM locations WHERE path = CAST('f.bin' AS BLOB))",
        [],
    )
    .unwrap();
    // A set that cannot be read is an error, never "nothing ruled out":
    // the scanner fails instead of comparing,
    let r = e.scan(Operation::Check, vec![file_vs("f.bin", &x)]);
    assert_eq!(r.outcome, "failed", "{:#}", r.summary);
    assert!(r.error.as_deref().unwrap().contains("malformed JSON"), "{:?}", r.error);
    // and so does the projection.
    assert!(try_publish_sample(&e, "f.bin", &x, "sample_match").is_err());
    // The source of a comparison is one of four.
    c.execute(
        "INSERT INTO scans (public_id, operation, targets, requested_at, state) VALUES ('scan_open', 'check', '[]', 0, 'running')",
        [],
    )
    .unwrap();
    let err = c
        .execute(
            "INSERT INTO reads (scan_id, location_id, attempt, method, compare_source, started_at, start_order)
             VALUES (?1, 1, 1, 'sample', 'guessed', 0, 0)",
            [c.last_insert_rowid()],
        )
        .unwrap_err();
    assert!(err.to_string().contains("CHECK constraint failed"), "{err}");
}

#[test]
fn no_sample_match_displaces_a_verification_or_lifts_a_contradiction() {
    let e = env();
    e.write("a.bin", &big(1, BIG));
    e.write("f.bin", &big(2, BIG));
    e.write("x.bin", &big(3, BIG));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let (a, f, x) = (blob(&e, "a.bin"), blob(&e, "f.bin"), blob(&e, "x.bin"));

    // A match with another Blob than the last full read found, on an
    // unchanged verified file and on a touched one.
    publish_sample(&e, "a.bin", &x, "sample_match");
    let s = e.state("a.bin").unwrap();
    assert_eq!((s.content.as_str(), s.blob.as_deref(), s.check.as_deref()), ("verified", Some(a.as_str()), Some("sample_match")));
    touch(&e, "a.bin");
    e.scan(Operation::Inventory, vec![dir("", Some(0))]);
    assert!(e.state("a.bin").unwrap().modified);
    publish_sample(&e, "a.bin", &x, "sample_match");
    assert_eq!(e.state("a.bin").unwrap().content, "verified", "not plausible x");

    // A match with a Blob a comparison ruled out, on a file never read in
    // full: plausible a from a sample, then x differs.
    e.write("new/g.bin", &big(1, BIG));
    e.scan(Operation::Check, vec![file_vs("new/g.bin", &a)]);
    e.scan(Operation::Check, vec![file_vs("new/g.bin", &x)]);
    assert_eq!(ruled_out(&e, "new/g.bin"), vec![x.clone()]);
    publish_sample(&e, "new/g.bin", &x, "sample_match");
    let s = e.state("new/g.bin").unwrap();
    assert_eq!((s.content.as_str(), s.blob.as_deref(), s.check.as_deref()), ("plausible", Some(a.as_str()), Some("sample_match")), "x stays ruled out");

    // A match with the very Blob a changed file ruled out.
    let mut edited = big(2, BIG);
    edited[0] ^= 1;
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("f.bin"), &edited).unwrap();
    e.scan(Operation::Check, vec![file("f.bin")]);
    assert_eq!(e.state("f.bin").unwrap().content, "changed");
    publish_sample(&e, "f.bin", &f, "sample_match");
    let s = e.state("f.bin").unwrap();
    assert_eq!((s.content.as_str(), s.blob.as_deref()), ("changed", Some(f.as_str())));
    e.assert_rebuild_matches();
}

// ----- the rule table of IMPLEMENTATION.md 1.9, row by row ----------------

/// The Blobs ruled out at the current occurrence of `path`.
fn ruled_out(e: &Env, path: &str) -> Vec<String> {
    let mut stmt = e
        .cat
        .conn
        .prepare(
            "SELECT b.public_id FROM occurrences o JOIN locations l ON l.id = o.location_id, json_each(o.ruled_out) j
             JOIN blobs b ON b.id = j.value WHERE l.path = ?1 AND o.ended_seq IS NULL ORDER BY b.public_id",
        )
        .unwrap();
    stmt.query_map([path.as_bytes()], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
}

/// A file's (content, Blob, check).
type State = (String, Option<String>, Option<String>);

/// Check `path` against `blob`: the scan's counts, the read's source, and
/// the file's state.
fn check_vs(e: &Env, path: &str, blob: &str) -> (serde_json::Value, Option<String>, State) {
    let r = e.scan(Operation::Check, vec![file_vs(path, blob)]);
    let s = e.state(path).unwrap();
    (r.summary["counts"].clone(), last_comparison(e, path).1, (s.content, s.blob, s.check))
}

fn st(content: &str, blob: &str, check: &str) -> State {
    (content.into(), Some(blob.into()), Some(check.into()))
}

#[test]
fn rule_1_a_new_or_unidentified_file_is_compared() {
    let e = env();
    e.write("a.bin", &big(1, BIG));
    e.write("b.bin", &big(2, BIG));
    e.write("p.txt", b"pear");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let (a, b, p) = (blob(&e, "a.bin"), blob(&e, "b.bin"), blob(&e, "p.txt"));
    e.write("new/g.bin", &big(1, BIG));
    e.write("new/h.bin", &big(3, BIG));
    e.write("new/q.txt", b"pea!");
    e.scan(Operation::Inventory, vec![dir("new", None)]);

    let (c, src, s) = check_vs(&e, "new/g.bin", &a);
    assert_eq!((c["sample_match"].as_u64(), src.as_deref(), s), (Some(1), Some("requested"), st("plausible", &a, "sample_match")));
    let (c, _, s) = check_vs(&e, "new/h.bin", &b);
    assert_eq!((c["sample_mismatch"].as_u64(), s), (Some(1), st("changed", &b, "sample_mismatch")));
    assert_eq!(ruled_out(&e, "new/h.bin"), vec![b.clone()]);
    let (c, _, s) = check_vs(&e, "new/q.txt", &p);
    assert_eq!(c["files_verified"], 1, "a full read up to 1 MiB");
    assert_eq!(s.0, "verified");
    assert_ne!(s.1.as_deref(), Some(p.as_str()));
    e.assert_rebuild_matches();
}

#[test]
fn rule_2_an_unchanged_verified_file_matching_its_blob_stays_verified() {
    let e = env();
    e.write("a.bin", &big(1, BIG));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let a = blob(&e, "a.bin");
    let (c, src, s) = check_vs(&e, "a.bin", &a);
    assert_eq!((c["sample_match"].as_u64(), src.as_deref(), s), (Some(1), Some("requested"), st("verified", &a, "sample_match")));
    assert!(ruled_out(&e, "a.bin").is_empty());
    e.assert_rebuild_matches();
}

#[test]
fn rule_2_an_unchanged_verified_file_whose_sample_differs_is_changed() {
    let e = env();
    e.write("a.bin", &big(1, BIG));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let a = blob(&e, "a.bin");
    // Bit rot: the content changed, the metadata did not. No scan can make
    // that happen here, so the sample is published by hand.
    publish_sample(&e, "a.bin", &a, "sample_mismatch");
    let s = e.state("a.bin").unwrap();
    assert_eq!((s.content.as_str(), s.blob.as_deref()), ("changed", Some(a.as_str())));
    assert_eq!(ruled_out(&e, "a.bin"), vec![a]);
    e.assert_rebuild_matches();
}

#[test]
fn rule_3_any_other_blob_is_ruled_out_after_a_full_read() {
    let e = env();
    let data = big(1, BIG);
    e.write("a.bin", &data);
    e.write("b.bin", &big(2, BIG));
    e.write("short.bin", &big(3, BIG - 1));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let (a, b, short) = (blob(&e, "a.bin"), blob(&e, "b.bin"), blob(&e, "short.bin"));
    // Verified, unchanged.
    let (c, src, s) = check_vs(&e, "a.bin", &b);
    assert_eq!((c["no_baseline"].as_u64(), c["bytes_read"].as_u64(), src.as_deref()), (Some(1), Some(0), Some("contradicted")));
    assert_eq!(s, st("verified", &a, "no_baseline"));
    assert!(ruled_out(&e, "a.bin").is_empty(), "not compared, so not ruled out by a comparison");
    let (c, src, s) = check_vs(&e, "a.bin", &short);
    assert_eq!((c["size_mismatch"].as_u64(), src.as_deref(), s), (Some(1), Some("contradicted"), st("verified", &a, "size_mismatch")));
    assert_eq!(ruled_out(&e, "a.bin"), vec![short]);
    // Verified but modified since, plausible a, and changed a: the same.
    touch(&e, "a.bin");
    let (c, _, s) = check_vs(&e, "a.bin", &b);
    assert_eq!((c["no_baseline"].as_u64(), s), (Some(1), st("verified", &a, "no_baseline")));
    e.scan(Operation::Check, vec![file("a.bin")]);
    assert_eq!(e.state("a.bin").unwrap().content, "plausible");
    let (c, _, s) = check_vs(&e, "a.bin", &b);
    assert_eq!((c["no_baseline"].as_u64(), s), (Some(1), st("plausible", &a, "no_baseline")));
    let mut edited = data.clone();
    edited[0] ^= 1;
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("a.bin"), &edited).unwrap();
    e.scan(Operation::Check, vec![file("a.bin")]);
    let (c, _, s) = check_vs(&e, "a.bin", &b);
    assert_eq!((c["no_baseline"].as_u64(), s), (Some(1), st("changed", &a, "no_baseline")));
    e.assert_rebuild_matches();
}

#[test]
fn rule_4_a_modified_verified_file_is_compared_with_its_own_blob() {
    let e = env();
    let data = big(1, BIG);
    e.write("a.bin", &data);
    e.scan(Operation::Verify, vec![dir("", None)]);
    let a = blob(&e, "a.bin");
    touch(&e, "a.bin");
    // A match makes it plausible.
    let (c, src, s) = check_vs(&e, "a.bin", &a);
    assert_eq!((c["sample_match"].as_u64(), src.as_deref(), s), (Some(1), Some("requested"), st("plausible", &a, "sample_match")));
    // A mismatch makes it changed.
    let mut edited = data.clone();
    edited[0] ^= 1;
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("a.bin"), &edited).unwrap();
    let (c, _, s) = check_vs(&e, "a.bin", &a);
    assert_eq!((c["sample_mismatch"].as_u64(), s), (Some(1), st("changed", &a, "sample_mismatch")));
    assert_eq!(ruled_out(&e, "a.bin"), vec![a]);
    e.assert_rebuild_matches();
}

#[test]
fn rule_5_a_plausible_file_never_read_in_full_is_compared() {
    let e = env();
    let data = big(1, BIG);
    let mut lookalike = data.clone();
    lookalike[65536 + 10] ^= 0x55;
    e.write("a.bin", &data);
    e.write("b.bin", &big(2, BIG));
    e.write("c.bin", &lookalike);
    e.scan(Operation::Verify, vec![dir("", None)]);
    let (a, b, c_) = (blob(&e, "a.bin"), blob(&e, "b.bin"), blob(&e, "c.bin"));
    e.write("new/g.bin", &data);
    let (c, _, s) = check_vs(&e, "new/g.bin", &a);
    assert_eq!((c["sample_match"].as_u64(), s), (Some(1), st("plausible", &a, "sample_match")));
    // A mismatch with another Blob rules that one out alone.
    let (c, src, s) = check_vs(&e, "new/g.bin", &b);
    assert_eq!((c["sample_mismatch"].as_u64(), src.as_deref(), s), (Some(1), Some("requested"), st("plausible", &a, "sample_mismatch")));
    assert_eq!(ruled_out(&e, "new/g.bin"), vec![b]);
    // A match with another makes the file plausibly that one.
    let (c, _, s) = check_vs(&e, "new/g.bin", &c_);
    assert_eq!((c["sample_match"].as_u64(), s), (Some(1), st("plausible", &c_, "sample_match")));
    e.assert_rebuild_matches();
}

#[test]
fn rule_6_a_changed_file_never_read_in_full_stays_changed() {
    let e = env();
    let data = big(3, BIG);
    let mut lookalike = data.clone();
    lookalike[65536 + 10] ^= 0x55;
    e.write("x.bin", &big(1, BIG));
    e.write("y.bin", &big(2, BIG));
    e.write("z.bin", &lookalike);
    e.scan(Operation::Verify, vec![dir("", None)]);
    let (x, y, z) = (blob(&e, "x.bin"), blob(&e, "y.bin"), blob(&e, "z.bin"));
    e.write("new/h.bin", &data);
    let (_, _, s) = check_vs(&e, "new/h.bin", &x);
    assert_eq!(s, st("changed", &x, "sample_mismatch"));
    let (c, _, s) = check_vs(&e, "new/h.bin", &y);
    assert_eq!((c["sample_mismatch"].as_u64(), s), (Some(1), st("changed", &x, "sample_mismatch")));
    let (c, _, s) = check_vs(&e, "new/h.bin", &z);
    assert_eq!((c["sample_match"].as_u64(), s), (Some(1), st("changed", &x, "sample_match")));
    let mut ruled = vec![x.clone(), y.clone()];
    ruled.sort();
    assert_eq!(ruled_out(&e, "new/h.bin"), ruled, "a match rules nothing out");
    e.assert_rebuild_matches();
}

#[test]
fn rule_7_a_ruled_out_blob_is_never_sampled() {
    let e = env();
    let data = big(1, BIG);
    e.write("f.bin", &data);
    e.write("p.txt", b"pear");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let (f, p) = (blob(&e, "f.bin"), blob(&e, "p.txt"));
    let mut edited = data.clone();
    edited[0] ^= 1;
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("f.bin"), &edited).unwrap();
    e.scan(Operation::Check, vec![file("f.bin")]);
    // Same size: not sampled.
    let (c, src, s) = check_vs(&e, "f.bin", &f);
    assert_eq!((c["no_baseline"].as_u64(), c["bytes_read"].as_u64(), src.as_deref()), (Some(1), Some(0), Some("contradicted")));
    assert_eq!(s, st("changed", &f, "no_baseline"));
    // Another size: a size mismatch, which refreshes the contradiction: the
    // content evidence is that read's.
    edited.push(0);
    fs::write(e.root.join("f.bin"), &edited).unwrap();
    let (c, src, s) = check_vs(&e, "f.bin", &f);
    assert_eq!((c["size_mismatch"].as_u64(), src.as_deref(), s), (Some(1), Some("contradicted"), st("changed", &f, "size_mismatch")));
    let (content_read, last_read): (i64, i64) = e
        .cat
        .conn
        .query_row(
            "SELECT o.content_read_id, (SELECT max(id) FROM reads WHERE location_id = o.location_id)
             FROM occurrences o JOIN locations l ON l.id = o.location_id
             WHERE l.path = CAST('f.bin' AS BLOB) AND o.ended_seq IS NULL",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(content_read, last_read);
    // A file up to 1 MiB is read in full.
    e.write("p.txt", b"pears");
    e.scan(Operation::Check, vec![file("p.txt")]);
    assert_eq!(e.state("p.txt").unwrap().content, "changed");
    e.write("p.txt", b"peaR");
    let (c, src, s) = check_vs(&e, "p.txt", &p);
    assert_eq!((c["files_verified"].as_u64(), src.as_deref(), s.0.as_str()), (Some(1), Some("requested"), "verified"));
    e.assert_rebuild_matches();
}

#[test]
fn rule_8_a_full_read_sets_what_is_ruled_out_afresh() {
    let e = env();
    let data = big(1, BIG);
    e.write("f.bin", &data);
    e.write("x.bin", &big(2, BIG));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let (f, x) = (blob(&e, "f.bin"), blob(&e, "x.bin"));
    let mut edited = data.clone();
    edited[0] ^= 1;
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("f.bin"), &edited).unwrap();
    e.scan(Operation::Check, vec![file("f.bin")]);
    assert_eq!(ruled_out(&e, "f.bin"), vec![f.clone()]);
    // The edited bytes, read in full, are a new Blob: f is no longer ruled
    // out by a comparison, but by the full read, like x.
    e.scan(Operation::Verify, vec![file_vs("f.bin", &x)]);
    let s = e.state("f.bin").unwrap();
    assert_eq!(s.content, "verified");
    let new = s.blob.unwrap();
    assert!(ruled_out(&e, "f.bin").is_empty());
    for other in [&f, &x] {
        let (c, src, _) = check_vs(&e, "f.bin", other);
        assert_eq!((c["no_baseline"].as_u64(), src.as_deref()), (Some(1), Some("contradicted")));
    }
    let (c, src, s) = check_vs(&e, "f.bin", &new);
    assert_eq!((c["sample_match"].as_u64(), src.as_deref(), s), (Some(1), Some("requested"), st("verified", &new, "sample_match")));
    e.assert_rebuild_matches();
}

#[test]
fn the_next_check_identifies_a_small_file_whose_size_changed() {
    let e = env();
    e.write("p.txt", b"pear");
    e.write("big.bin", &big(1, BIG));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let (p, b) = (blob(&e, "p.txt"), blob(&e, "big.bin"));
    // A byte appended to the small file; the large one cut below 1 MiB.
    e.write("p.txt", b"pears");
    let f = fs::File::options().write(true).open(e.root.join("big.bin")).unwrap();
    f.set_len(100 * 1024).unwrap();
    drop(f);

    let r = e.scan(Operation::Check, vec![dir("", None)]);
    assert_eq!((r.summary["counts"]["size_mismatch"].as_u64(), r.summary["counts"]["bytes_read"].as_u64()), (Some(2), Some(0)));
    assert_eq!(e.state("p.txt").unwrap().content, "changed");
    // A requested comparison with the ruled-out Blob still compares sizes.
    let r = e.scan(Operation::Check, vec![file_vs("p.txt", &p)]);
    assert_eq!((r.summary["counts"]["size_mismatch"].as_u64(), r.summary["counts"]["bytes_read"].as_u64()), (Some(1), Some(0)));
    // The usual Check reads both in full now and identifies them (§6.1).
    let r = e.scan(Operation::Check, vec![dir("", None)]);
    assert_eq!(r.summary["counts"]["files_verified"], 2, "{:#}", r.summary);
    for (path, old) in [("p.txt", &p), ("big.bin", &b)] {
        let s = e.state(path).unwrap();
        assert_eq!(s.content, "verified", "{path}");
        assert_ne!(s.blob.as_ref(), Some(old), "{path}");
        assert_eq!(last_comparison(&e, path), (Some(old.clone()), Some("contradicted".into())), "{path}");
    }
    e.assert_rebuild_matches();
}

#[test]
fn what_is_ruled_out_belongs_to_the_occurrence_not_the_path() {
    let e = env();
    e.write("f.bin", &big(1, BIG));
    e.write("x.bin", &big(2, BIG));
    e.write("y.bin", &big(3, BIG));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let x = blob(&e, "x.bin");
    // x is ruled out at f by its full read, and at g, never read in full,
    // by a comparison.
    touch(&e, "f.bin");
    let r = e.scan(Operation::Check, vec![file_vs("f.bin", &x)]);
    assert_eq!(r.summary["counts"]["no_baseline"], 1);
    e.write("g.bin", &big(3, BIG));
    e.scan(Operation::Check, vec![file_vs("g.bin", &x)]);
    assert_eq!(ruled_out(&e, "g.bin"), vec![x.clone()]);
    // Another file, holding x's bytes, renamed over each: a new object, so
    // a new occurrence, at which nothing is ruled out.
    for path in ["f.bin", "g.bin"] {
        fs::write(e.root.join("new.tmp"), big(2, BIG)).unwrap();
        fs::rename(e.root.join("new.tmp"), e.root.join(path)).unwrap();
        let r = e.scan(Operation::Check, vec![file_vs(path, &x)]);
        assert_eq!(r.summary["counts"]["sample_match"], 1, "{path}");
        let s = e.state(path).unwrap();
        assert_eq!((s.content.as_str(), s.blob.as_deref()), ("plausible", Some(x.as_str())), "{path}");
    }
    e.assert_rebuild_matches();
}
