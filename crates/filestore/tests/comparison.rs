//! A file target of a Check or Verify that names the Blob to compare the
//! file with (DESIGN.md §6.1, `Target::compare_blob`).

mod common;

use std::fs;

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

#[test]
fn a_mismatch_with_a_wrong_blob_rules_out_only_that_blob() {
    let e = env();
    e.write("x.bin", &big(1, BIG));
    e.write("y.bin", &big(2, BIG));
    e.write("short.bin", &big(3, BIG - 1));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let (x, y, short) = (blob(&e, "x.bin"), blob(&e, "y.bin"), blob(&e, "short.bin"));

    // Same size: the samples differ.
    let r = e.scan(Operation::Check, vec![file_vs("x.bin", &y)]);
    assert_eq!(r.summary["counts"]["sample_mismatch"], 1);
    let s = e.state("x.bin").unwrap();
    assert_eq!(s.content, "verified", "the verification of x is untouched");
    assert_eq!(s.blob.as_deref(), Some(x.as_str()));
    assert_eq!(s.check.as_deref(), Some("sample_mismatch"));
    assert_eq!(last_comparison(&e, "x.bin"), (Some(y.clone()), Some("requested".into())));

    // Another size: no content is read.
    let r = e.scan(Operation::Check, vec![file_vs("x.bin", &short)]);
    assert_eq!(r.summary["counts"]["size_mismatch"], 1);
    assert_eq!(r.summary["counts"]["bytes_read"], 0);
    let s = e.state("x.bin").unwrap();
    assert_eq!((s.content.as_str(), s.blob.as_deref()), ("verified", Some(x.as_str())));
    assert_eq!(s.check.as_deref(), Some("size_mismatch"));
    assert!(read_event(&e, "x.bin").contains(&format!("against the requested {short}: size differs")));

    // A file never identified is ruled out as the requested Blob.
    e.write("z.bin", &big(4, BIG));
    let r = e.scan(Operation::Check, vec![file_vs("z.bin", &y)]);
    assert_eq!(r.summary["counts"]["sample_mismatch"], 1);
    let s = e.state("z.bin").unwrap();
    assert_eq!((s.content.as_str(), s.blob.as_deref()), ("changed", Some(y.as_str())));
    e.assert_rebuild_matches();
}

#[test]
fn a_sample_match_with_another_blob_leaves_a_verification_in_place() {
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

    let r = e.scan(Operation::Check, vec![file_vs("a.bin", &b)]);
    assert_eq!(r.summary["counts"]["sample_match"], 1);
    let s = e.state("a.bin").unwrap();
    assert_eq!(s.content, "verified", "a sample match never displaces a verification");
    assert_eq!(s.blob.as_deref(), Some(a.as_str()));
    assert_eq!(s.check.as_deref(), Some("sample_match"));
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
    let r = e.scan(Operation::Check, vec![file_vs("f.bin", &a)]);
    assert_eq!(r.summary["counts"]["no_baseline"], 1);

    // Another Blob that differs is ruled out too; the contradiction stays.
    let r = e.scan(Operation::Check, vec![file_vs("f.bin", &x)]);
    assert_eq!(r.summary["counts"]["sample_mismatch"], 1);
    changed_a(&e);
    assert_eq!(e.state("f.bin").unwrap().check.as_deref(), Some("sample_mismatch"));
    // Another Blob that matches lifts nothing either.
    let r = e.scan(Operation::Check, vec![file_vs("f.bin", &y)]);
    assert_eq!(r.summary["counts"]["sample_match"], 1);
    changed_a(&e);

    // The original bytes put back in place: neither ruled-out Blob is
    // sampled, requested or not.
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("f.bin"), &original).unwrap();
    for target in [file_vs("f.bin", &a), file("f.bin"), file_vs("f.bin", &x)] {
        let r = e.scan(Operation::Check, vec![target]);
        assert_eq!((r.summary["counts"]["no_baseline"].as_u64(), r.summary["counts"]["sample_match"].as_u64()), (Some(1), Some(0)));
        changed_a(&e);
    }
    e.assert_rebuild_matches();

    // A Verify re-establishes the content and clears what was ruled out.
    e.scan(Operation::Verify, vec![file("f.bin")]);
    let s = e.state("f.bin").unwrap();
    assert_eq!((s.content.as_str(), s.blob.as_deref()), ("verified", Some(a.as_str())));
    let r = e.scan(Operation::Check, vec![file_vs("f.bin", &x)]);
    assert_eq!(r.summary["counts"]["sample_mismatch"], 1, "x may be compared again");
    e.assert_rebuild_matches();
}
