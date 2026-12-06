//! The expected-tree report (DESIGN.md §3.3, `report.rs`): every expected
//! path classified once, from the evidence of the scan that checked the
//! tree.

mod common;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};

use common::{Env, big, dir, env};
use filestore::report::{self, Expected, Outcome, TreeReport};
use filestore::scan::Operation;

const BIG: usize = 3 * 1024 * 1024 + 123;
const CAFE: &[u8] = b"caf\xe9.txt";

/// The tree under `b`: small files, the same content twice, an empty file,
/// a file over 1 MiB, a name that is not UTF-8, and subdirectories.
fn tree(e: &Env) {
    e.write("b/a.txt", b"alpha");
    e.write("b/same.txt", b"alpha");
    e.write("b/empty.txt", b"");
    e.write("b/big.bin", &big(1, BIG));
    fs::write(e.root.join("b").join(OsStr::from_bytes(CAFE)), b"cafe").unwrap();
    e.write("b/sub/e.txt", b"echo");
    e.write("b/locked/f.txt", b"foxtrot");
    e.write("b/gone.txt", b"golf");
    e.write("b/edited.txt", b"hotel");
    e.write("b/grown.txt", b"mike");
    e.write("b/typed", b"india");
    e.write("b/deep/er/g.txt", b"juliet");
}

/// The mapping of every file under `b` to the Blob verified there.
fn mapping(e: &Env) -> Vec<Expected> {
    let mut stmt = e
        .cat
        .conn
        .prepare(
            "SELECT substr(l.path, 3), o.content_blob_id FROM occurrences o JOIN locations l ON l.id = o.location_id
             WHERE o.ended_seq IS NULL AND o.kind = 'file' AND o.content = 'verified' AND l.path >= X'622f' AND l.path < X'6230'",
        )
        .unwrap();
    stmt.query_map([], |r| Ok(Expected { path: r.get(0)?, blob: r.get(1)? })).unwrap().map(|r| r.unwrap()).collect()
}

fn outcome<'r>(r: &'r TreeReport, path: &str) -> &'r report::PathResult {
    r.paths.iter().find(|p| p.path == path).unwrap_or_else(|| panic!("{path} is not in the report: {r:#?}"))
}

#[test]
fn every_expected_path_is_classified_once() {
    let e = env();
    tree(&e);
    e.scan(Operation::Verify, vec![dir("", None)]);
    let expected = mapping(&e);
    assert_eq!(expected.len(), 12);
    let blob = |path: &str| e.state(path).unwrap().blob.unwrap();
    let alpha = blob("b/a.txt");
    assert_eq!(blob("b/same.txt"), alpha, "one Blob at two paths");

    // Changes: a deleted file, an edited one, a file replaced by a
    // directory, a directory that cannot be listed, and additions.
    fs::remove_file(e.root.join("b/gone.txt")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(10));
    e.write("b/edited.txt", b"HOTEL");
    e.write("b/grown.txt", b"mike, grown");
    fs::remove_file(e.root.join("b/typed")).unwrap();
    fs::create_dir(e.root.join("b/typed")).unwrap();
    e.write("b/new.txt", b"kilo");
    e.write("b/newdir/n.txt", b"lima");
    fs::create_dir(e.root.join("b/emptydir")).unwrap();
    symlink("a.txt", e.root.join("b/link")).unwrap();
    let locked = e.root.join("b/locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let r = e.scan(Operation::Check, vec![dir("b", None)]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(r.outcome, "finished_with_gaps", "the locked directory is a gap");

    let rep = report::expected_tree(&e.cat.conn, r.scan_id, b"b", &expected).unwrap();
    let o = |p: &str| outcome(&rep, p).outcome;
    // Check reads files up to 1 MiB in full and samples larger ones.
    for p in ["a.txt", "same.txt", "empty.txt", "caf%E9.txt", "sub/e.txt", "deep/er/g.txt"] {
        assert_eq!(o(p), Outcome::VerifiedMatch, "{p}");
    }
    assert_eq!(outcome(&rep, "same.txt").expected, alpha);
    assert_eq!(o("big.bin"), Outcome::SampleMatch);
    assert_eq!(o("gone.txt"), Outcome::Missing);
    let edited = outcome(&rep, "edited.txt");
    assert_eq!(edited.outcome, Outcome::Changed, "same size: read in full");
    assert_eq!(edited.found, e.state("b/edited.txt").unwrap().blob, "names what is there now");
    let grown = outcome(&rep, "grown.txt");
    assert_eq!((grown.outcome, grown.found.as_ref()), (Outcome::Changed, None));
    assert_eq!(grown.reason.as_deref(), Some("the size differs"));
    let typed = outcome(&rep, "typed");
    assert_eq!((typed.outcome, typed.kind.as_deref()), (Outcome::Changed, Some("dir")));
    let f = outcome(&rep, "locked/f.txt");
    assert_eq!(f.outcome, Outcome::Unresolved, "not missing: its directory was not listed");
    assert!(f.reason.as_deref().unwrap().contains("listing failed"), "{f:?}");

    let c = &rep.counts;
    assert_eq!(
        (c.expected, c.verified_match, c.sample_match, c.changed, c.missing, c.unresolved),
        (12, 6, 1, 3, 1, 1)
    );
    assert_eq!(rep.added, vec!["new.txt", "newdir/n.txt"]);
    assert_eq!(c.added, 2);
    let structure: Vec<(&str, Option<&str>)> =
        rep.structure.iter().map(|s| (s.path.as_str(), s.kind.as_deref())).collect();
    assert_eq!(structure, vec![("emptydir", Some("dir")), ("link", Some("symlink")), ("newdir", Some("dir"))]);
    assert_eq!(rep.unlisted, vec!["locked"]);
    e.assert_rebuild_matches();
}

#[test]
fn absence_needs_a_usable_listing_in_the_checked_scan() {
    let e = env();
    tree(&e);
    e.scan(Operation::Verify, vec![dir("", None)]);
    let expected = mapping(&e);
    fs::remove_dir_all(e.root.join("b/sub")).unwrap();
    fs::remove_dir_all(e.root.join("b/deep")).unwrap();
    e.write("b/deep", b"a file where a directory was");

    // A scan that lists only `b` itself: below it nothing is established.
    let r = e.scan(Operation::Verify, vec![dir("b", Some(0))]);
    let rep = report::expected_tree(&e.cat.conn, r.scan_id, b"b", &expected).unwrap();
    assert_eq!(outcome(&rep, "a.txt").outcome, Outcome::VerifiedMatch);
    assert_eq!(outcome(&rep, "big.bin").outcome, Outcome::VerifiedMatch, "a Verify reads it in full");
    // `sub` is absent from b's complete listing; `deep` is now a file.
    assert_eq!(outcome(&rep, "sub/e.txt").outcome, Outcome::Missing);
    let g = outcome(&rep, "deep/er/g.txt");
    assert_eq!(g.outcome, Outcome::Missing, "{g:?}");
    assert!(g.reason.as_deref().unwrap().contains("not a directory"));
    let f = outcome(&rep, "locked/f.txt");
    assert_eq!(f.outcome, Outcome::Unresolved, "`locked` was not listed by this scan");
    assert!(f.reason.as_deref().unwrap().contains("locked was not listed"), "{f:?}");
    assert_eq!(rep.unlisted, vec!["locked"]);
    assert!(rep.added.contains(&"deep".to_string()));
    let deep = rep.structure.iter().find(|s| s.path == "deep").unwrap();
    assert_eq!((deep.kind.as_deref(), deep.expected.as_deref()), (Some("file"), Some("dir")));

    // A base the scan could not resolve: nothing is missing.
    fs::rename(e.root.join("b"), e.root.join("moved")).unwrap();
    let r = e.scan(Operation::Check, vec![dir("b", None)]);
    let rep = report::expected_tree(&e.cat.conn, r.scan_id, b"b", &expected).unwrap();
    assert_eq!(rep.counts.unresolved, 12);
    assert!(rep.paths.iter().all(|p| p.reason.as_deref().unwrap().contains("its listing failed")), "{rep:#?}");
    assert_eq!(rep.unlisted, vec![""]);

    // The same mapping at the new base: the scan of the root establishes
    // every path; content that a Check cannot compare stays unresolved.
    let r = e.scan(Operation::Check, vec![dir("", None)]);
    let rep = report::expected_tree(&e.cat.conn, r.scan_id, b"moved", &expected).unwrap();
    assert_eq!(outcome(&rep, "a.txt").outcome, Outcome::VerifiedMatch);
    let big = outcome(&rep, "big.bin");
    assert_eq!(big.outcome, Outcome::Unresolved, "no comparison target at a new path: {big:?}");
    assert!(big.reason.as_deref().unwrap().starts_with("no baseline"), "{big:?}");
    assert_eq!(outcome(&rep, "sub/e.txt").outcome, Outcome::Missing);
    e.assert_rebuild_matches();
}

#[test]
fn a_file_that_cannot_be_opened_is_unresolved() {
    let e = env();
    e.write("b/a.txt", b"alpha");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let expected = mapping(&e);
    let a = e.root.join("b/a.txt");
    fs::set_permissions(&a, fs::Permissions::from_mode(0o000)).unwrap();
    let r = e.scan(Operation::Check, vec![dir("b", None)]);
    fs::set_permissions(&a, fs::Permissions::from_mode(0o644)).unwrap();
    let rep = report::expected_tree(&e.cat.conn, r.scan_id, b"b", &expected).unwrap();
    let p = outcome(&rep, "a.txt");
    assert_eq!(p.outcome, Outcome::Unresolved);
    assert!(p.reason.as_deref().unwrap().contains("open failed"), "{p:?}");
    assert!(rep.added.is_empty() && rep.structure.is_empty() && rep.unlisted.is_empty(), "{rep:#?}");
}

/// A scan that lists `b` once, with no entries, as the scanner would
/// record a listing that came out `stability` and `location`.
fn hand_listing(e: &Env, stability: &str, location: &str) -> i64 {
    let c = &e.cat.conn;
    c.execute(
        "INSERT INTO scans (public_id, operation, targets, requested_at, state)
         VALUES ('scan_by_hand_' || ?1 || ?2, 'check', '[]', 0, 'running')",
        [stability, location],
    )
    .unwrap();
    let scan = c.last_insert_rowid();
    let b: i64 = c.query_row("SELECT id FROM locations WHERE path = CAST('b' AS BLOB)", [], |r| r.get(0)).unwrap();
    c.execute(
        "INSERT INTO observations (scan_id, location_id, role, kind, observed_at, event_order) VALUES (?1, ?2, 'opened', 'dir', 0, 1)",
        [scan, b],
    )
    .unwrap();
    let dir_obs = c.last_insert_rowid();
    c.execute(
        "INSERT INTO enumerations (scan_id, location_id, dir_obs_id, attempt, started_at, start_order) VALUES (?1, ?2, ?3, 1, 0, 1)",
        [scan, b, dir_obs],
    )
    .unwrap();
    c.execute(
        "INSERT INTO enumeration_results (enumeration_id, listing, stability, entries, location_check, finished_at, end_order)
         VALUES (?1, 'complete', ?2, 0, ?3, 0, 2)",
        rusqlite::params![c.last_insert_rowid(), stability, location],
    )
    .unwrap();
    scan
}

#[test]
fn only_a_stable_confirmed_listing_establishes_absence() {
    let e = env();
    e.write("b/x.txt", b"xray");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let expected = mapping(&e);
    let x = |scan: i64| report::expected_tree(&e.cat.conn, scan, b"b", &expected).unwrap().paths.remove(0);

    let p = x(hand_listing(&e, "stable", "confirmed"));
    assert_eq!(p.outcome, Outcome::Missing, "{p:?}");
    let p = x(hand_listing(&e, "unstable", "confirmed"));
    assert_eq!(p.outcome, Outcome::Unresolved, "{p:?}");
    assert!(p.reason.as_deref().unwrap().contains("unstable"), "{p:?}");
    let p = x(hand_listing(&e, "stable", "contradicted"));
    assert_eq!(p.outcome, Outcome::Unresolved, "{p:?}");
    assert!(p.reason.as_deref().unwrap().contains("could not be confirmed"), "{p:?}");
}

#[test]
fn a_read_whose_location_is_not_confirmed_is_unresolved() {
    let e = env();
    e.write("b/x.txt", b"xray");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let expected = mapping(&e);
    // A full read that recognized the expected Blob, whose location check
    // then found another object at the path: recorded by hand, as the
    // scanner would record such a race.
    let c = &e.cat.conn;
    c.execute(
        "INSERT INTO scans (public_id, operation, targets, requested_at, state) VALUES ('scan_by_hand', 'check', '[]', 0, 'running')",
        [],
    )
    .unwrap();
    let scan = c.last_insert_rowid();
    let x: i64 = c.query_row("SELECT id FROM locations WHERE path = CAST('b/x.txt' AS BLOB)", [], |r| r.get(0)).unwrap();
    c.execute(
        "INSERT INTO observations (scan_id, location_id, role, kind, ino, size, observed_at, event_order)
         VALUES (?1, ?2, 'opened', 'file', 1, 4, 0, 1)",
        [scan, x],
    )
    .unwrap();
    let obs = c.last_insert_rowid();
    c.execute(
        "INSERT INTO reads (scan_id, location_id, opened_obs_id, attempt, method, started_at, start_order)
         VALUES (?1, ?2, ?3, 1, 'full', 0, 2)",
        [scan, x, obs],
    )
    .unwrap();
    c.execute(
        "INSERT INTO read_results (read_id, content, bytes_read, recognized_blob_id, location_check, location_reason,
                                   location_checked_at, finished_at, end_order)
         VALUES (?1, 'full_recognition', 4, ?2, 'contradicted', 'a different object is at this path', 0, 0, 3)",
        [c.last_insert_rowid(), expected[0].blob],
    )
    .unwrap();
    let rep = report::expected_tree(c, scan, b"b", &expected).unwrap();
    let p = &rep.paths[0];
    assert_eq!(p.outcome, Outcome::Unresolved, "{p:?}");
    assert!(p.reason.as_deref().unwrap().contains("could not be confirmed at this path (contradicted"), "{p:?}");
}
