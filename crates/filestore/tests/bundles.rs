//! Checking a bundle at a base directory (DESIGN.md §12.3, §12.4;
//! OPEN_QUESTIONS.md Q14): a Check or Verify that names the bundle, the
//! report of its scan, and the state stored as a rebuildable view.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use common::{Env, big, dir, env, file};
use filestore::bundles::{self, CheckDetail};
use filestore::links::{self, Submission};
use filestore::scan::{self, Operation, RunOutcome, ScanRequest, Target};
use filestore::{Error, project, semantic};
use serde_json::{Value, json};

const BIG: usize = 3 * 1024 * 1024 + 123;

/// The item of DESIGN.md §12.4, small: two files over 1 MiB.
fn crab(e: &Env, base: &str) {
    e.write(&format!("{base}/crab.mp4"), &big(1, BIG));
    e.write(&format!("{base}/crab.ogv"), &big(2, BIG));
    e.write(&format!("{base}/crab_meta.xml"), b"<metadata/>");
    e.write(&format!("{base}/__ia_thumb.jpg"), b"thumb");
    e.write(&format!("{base}/sub/notes.txt"), b"");
}

const CRAB: [&str; 5] = ["crab.mp4", "crab.ogv", "crab_meta.xml", "__ia_thumb.jpg", "sub/notes.txt"];

/// Declare the files at `paths` under `base` a bundle.
fn declare(e: &Env, base: &str, paths: &[&str]) -> String {
    let mut text = json!({"filestore_links": 1, "submitter": {"name": "test", "version": "1", "configuration": "default"}, "base": base, "bundle": true}).to_string();
    for p in paths {
        text.push('\n');
        text.push_str(&json!({"path": p}).to_string());
    }
    match links::submit(&e.cat.conn, &text).unwrap() {
        Submission::Accepted(a) => a.id,
        Submission::Rejected(r) => panic!("{}", r.message()),
    }
}

fn request(operation: Operation, bundle: &str, targets: Vec<Target>) -> ScanRequest {
    ScanRequest { operation, targets, extractors: vec![], bundle: Some(bundle.into()) }
}

/// Check bundle `stmt` at `base` with a scan of `operation`.
fn check(e: &Env, operation: Operation, stmt: &str, base: &str) -> (RunOutcome, CheckDetail) {
    let r = scan::submit(&e.cat.conn, &request(operation, stmt, vec![dir(base, None)]), None).unwrap();
    let out = scan::run(&e.cat, r.id, &scan::NoHooks).unwrap();
    let c = bundles::check_detail(&e.cat.conn, r.id).unwrap_or_else(|err| panic!("{err}: {:#}", out.summary));
    (out, c)
}

fn state(c: &CheckDetail) -> &str {
    &c.summary.state
}

fn outcome<'c>(c: &'c CheckDetail, path: &str) -> &'c Value {
    c.report["paths"].as_array().unwrap().iter().find(|p| p["path"] == path).unwrap()
}

#[test]
fn a_bundle_is_intact_after_verify_and_plausibly_intact_after_check() {
    let e = env();
    crab(&e, "mirror/crab");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "mirror/crab", &CRAB);

    let (r, c) = check(&e, Operation::Verify, &stmt, "mirror/crab");
    assert_eq!(r.outcome, "succeeded");
    assert_eq!(state(&c), "intact", "{:#}", c.report);
    assert_eq!(c.summary.counts["verified_match"], 5);
    assert_eq!((c.statement.as_str(), c.summary.base.as_str(), c.summary.operation.as_str()), (stmt.as_str(), "mirror/crab", "verify"));
    // Every read compared with the bundle's Blob for its path.
    let requested = e.count(&format!(
        "SELECT count(*) FROM reads r JOIN manifest_links k ON k.blob_id = r.compared_blob_id
         WHERE r.scan_id = {} AND r.compare_source = 'requested'",
        r.scan_id
    ));
    assert_eq!(requested, 5);

    let (_, c) = check(&e, Operation::Check, &stmt, "mirror/crab");
    assert_eq!(state(&c), "plausibly_intact", "the large files match by sample: {:#}", c.report);
    assert_eq!((c.summary.counts["verified_match"].as_u64(), c.summary.counts["sample_match"].as_u64()), (Some(3), Some(2)));
    assert_eq!(e.state("mirror/crab/crab.mp4").unwrap().content, "verified", "a sample match keeps the verification");

    // Views show the latest check at each base.
    let latest = bundles::latest_checks(&e.cat.conn, statement_row(&e, &stmt)).unwrap();
    assert_eq!(latest.len(), 1);
    assert_eq!((latest[0].state.as_str(), latest[0].operation.as_str()), ("plausibly_intact", "check"));
    assert_eq!(e.count("SELECT count(*) FROM bundle_checks"), 2, "earlier checks stay");
    e.assert_rebuild_matches();
}

/// Give a file a later modification time.
fn touch(path: &std::path::Path) {
    let f = fs::File::options().write(true).open(path).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
}

fn statement_row(e: &Env, stmt: &str) -> i64 {
    e.cat.conn.query_row("SELECT id FROM link_statements WHERE public_id = ?1", [stmt], |r| r.get(0)).unwrap()
}

#[test]
fn a_moved_bundle_is_intact_at_its_new_base() {
    let e = env();
    crab(&e, "mirror/crab");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "mirror/crab", &CRAB);
    fs::create_dir_all(e.root.join("archive/ia")).unwrap();
    fs::rename(e.root.join("mirror/crab"), e.root.join("archive/ia/crab")).unwrap();

    // At the new paths nothing was verified; the bundle supplies what to
    // compare with.
    let (_, c) = check(&e, Operation::Check, &stmt, "archive/ia/crab");
    assert_eq!(state(&c), "plausibly_intact", "{:#}", c.report);
    assert_eq!(c.summary.counts["sample_match"], 2);
    let (_, c) = check(&e, Operation::Verify, &stmt, "archive/ia/crab");
    assert_eq!(state(&c), "intact");

    // At the old base nothing is left; the scan could not list it.
    let (_, c) = check(&e, Operation::Check, &stmt, "mirror/crab");
    assert_eq!(state(&c), "unresolved", "absence needs a listing: {:#}", c.report);
    let latest = bundles::latest_checks(&e.cat.conn, statement_row(&e, &stmt)).unwrap();
    let got: Vec<(&str, &str)> = latest.iter().map(|c| (c.base.as_str(), c.state.as_str())).collect();
    assert_eq!(got, vec![("archive/ia/crab", "intact"), ("mirror/crab", "unresolved")]);
    e.assert_rebuild_matches();
}

#[test]
fn a_changed_or_missing_file_damages_a_bundle_and_an_added_one_does_not() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c", &CRAB);

    // Added files are reported beside the state.
    e.write("c/notes.txt", b"added");
    let (_, c) = check(&e, Operation::Check, &stmt, "c");
    assert_eq!(state(&c), "plausibly_intact");
    assert_eq!(c.report["added"], json!(["notes.txt"]));
    assert_eq!(c.summary.counts["added"], 1);
    let (_, c) = check(&e, Operation::Verify, &stmt, "c");
    assert_eq!((state(&c), c.summary.counts["added"].as_u64()), ("intact", Some(1)));

    // One file edited in place.
    let mut ogv = big(2, BIG);
    ogv[0] ^= 1;
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("c/crab.ogv"), &ogv).unwrap();
    let (_, c) = check(&e, Operation::Check, &stmt, "c");
    assert_eq!(state(&c), "damaged");
    assert_eq!(outcome(&c, "crab.ogv")["outcome"], "changed");
    assert_eq!(outcome(&c, "crab.ogv")["reason"], "the sampled content differs");
    fs::write(e.root.join("c/crab.ogv"), big(2, BIG)).unwrap();
    let (_, c) = check(&e, Operation::Verify, &stmt, "c");
    assert_eq!(state(&c), "intact", "restored");

    // One file deleted.
    fs::remove_file(e.root.join("c/crab_meta.xml")).unwrap();
    let (_, c) = check(&e, Operation::Check, &stmt, "c");
    assert_eq!(state(&c), "damaged");
    assert_eq!(outcome(&c, "crab_meta.xml")["outcome"], "missing");
    e.assert_rebuild_matches();
}

#[test]
fn a_file_that_cannot_be_read_leaves_the_bundle_unresolved() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c", &CRAB);
    let mp4 = e.root.join("c/crab.mp4");
    fs::set_permissions(&mp4, fs::Permissions::from_mode(0o000)).unwrap();
    let (r, c) = check(&e, Operation::Check, &stmt, "c");
    fs::set_permissions(&mp4, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(r.outcome, "finished_with_gaps");
    assert_eq!(state(&c), "unresolved");
    assert_eq!(outcome(&c, "crab.mp4")["outcome"], "unresolved");
    // A deleted file still makes it damaged: damage outranks doubt.
    fs::remove_file(e.root.join("c/__ia_thumb.jpg")).unwrap();
    fs::set_permissions(&mp4, fs::Permissions::from_mode(0o000)).unwrap();
    let (_, c) = check(&e, Operation::Check, &stmt, "c");
    fs::set_permissions(&mp4, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(state(&c), "damaged");
    e.assert_rebuild_matches();
}

#[test]
fn bundles_sharing_a_blob_are_checked_apart() {
    let e = env();
    crab(&e, "one");
    e.write("two/video.mp4", &big(1, BIG));
    e.write("two/same.mp4", &big(1, BIG));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let one = declare(&e, "one", &CRAB);
    let two = declare(&e, "two", &["video.mp4", "same.mp4"]);
    let blob = semantic::blob_id(&e.cat.conn, &e.state("one/crab.mp4").unwrap().blob.unwrap()).unwrap();
    let statements: Vec<String> = links::links_of_blob(&e.cat.conn, blob).unwrap().into_iter().map(|l| l.statement).collect();
    assert_eq!(statements, vec![one.clone(), two.clone(), two.clone()], "one Blob at two paths of one bundle");

    let (_, c) = check(&e, Operation::Verify, &two, "two");
    assert_eq!(state(&c), "intact");
    // The other bundle at this base: its other files are missing, and the
    // files here that it does not list are added.
    let (_, c) = check(&e, Operation::Verify, &one, "two");
    assert_eq!(state(&c), "damaged");
    assert_eq!(c.summary.counts["missing"], 5);
    assert_eq!(c.report["added"], json!(["same.mp4", "video.mp4"]));
    let (_, c) = check(&e, Operation::Verify, &one, "one");
    assert_eq!(state(&c), "intact");
    e.assert_rebuild_matches();
}

#[test]
fn a_bundle_with_no_current_occurrence_stays_declared() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c", &CRAB);
    fs::remove_dir_all(e.root.join("c")).unwrap();
    e.scan(Operation::Inventory, vec![dir("", None)]);
    assert!(e.state("c").is_none());

    let (_, c) = check(&e, Operation::Verify, &stmt, "c");
    assert_eq!(state(&c), "unresolved", "the base cannot be listed: nothing is missing");
    assert_eq!(c.report["unlisted"], json!([""]));
    // The links remain current, attached to content.
    let blob = semantic::blob_id(&e.cat.conn, outcome(&c, "crab.mp4")["expected"].as_str().unwrap()).unwrap();
    assert_eq!(links::links_of_blob(&e.cat.conn, blob).unwrap().len(), 1);
    assert_eq!(links::detail(&e.cat.conn, &stmt).unwrap().statement.status, "current");
    // An empty directory where it was: now every file is missing.
    fs::create_dir(e.root.join("c")).unwrap();
    let (_, c) = check(&e, Operation::Check, &stmt, "c");
    assert_eq!((state(&c), c.summary.counts["missing"].as_u64()), ("damaged", Some(5)));
    e.assert_rebuild_matches();
}

#[test]
fn bundle_checks_are_rebuilt_from_the_evidence() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c", &CRAB);
    check(&e, Operation::Check, &stmt, "c");
    e.write("c/extra.txt", b"x");
    check(&e, Operation::Verify, &stmt, "c");
    let before = project::snapshot(&e.cat.conn).unwrap();
    assert_eq!(before.iter().filter(|l| l.starts_with("bundle_check|")).count(), 2);
    e.cat.conn.execute("DELETE FROM bundle_checks", []).unwrap();
    project::rebuild(&e.cat.conn).unwrap();
    assert_eq!(project::snapshot(&e.cat.conn).unwrap(), before);
    // A withdrawn bundle keeps its checks; it cannot be checked again.
    links::withdraw(&e.cat.conn, &stmt).unwrap();
    project::rebuild(&e.cat.conn).unwrap();
    assert_eq!(project::snapshot(&e.cat.conn).unwrap(), before);
    let err = scan::submit(&e.cat.conn, &request(Operation::Check, &stmt, vec![dir("c", None)]), None).unwrap_err();
    assert!(matches!(&err, Error::Conflict(m) if m.contains("withdrawn")), "{err}");
}

#[test]
fn a_bundle_check_needs_a_check_or_verify_of_one_base() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c", &CRAB);
    let submit = |r: ScanRequest| scan::submit(&e.cat.conn, &r, None);
    let scans = e.count("SELECT count(*) FROM scans");
    let invalid = |r: ScanRequest, needle: &str| {
        let err = submit(r).unwrap_err();
        assert!(matches!(&err, Error::Invalid(m) if m.contains(needle)), "{needle}: {err}");
    };
    invalid(request(Operation::Inventory, &stmt, vec![dir("c", None)]), "inventory");
    invalid(request(Operation::Check, &stmt, vec![dir("c", Some(0))]), "one target");
    invalid(request(Operation::Check, &stmt, vec![dir("c", None), dir("d", None)]), "one target");
    invalid(request(Operation::Check, &stmt, vec![file("c/crab.mp4")]), "one target");
    assert!(matches!(submit(request(Operation::Check, "stmt_nope", vec![dir("c", None)])), Err(Error::NotFound(_))));
    let newer = {
        let mut text = json!({"filestore_links": 1, "submitter": {"name": "t", "version": "1", "configuration": "c"}, "base": "c", "bundle": true, "replaces": stmt}).to_string();
        text.push_str("\n{\"path\": \"crab.mp4\"}");
        match links::submit(&e.cat.conn, &text).unwrap() {
            Submission::Accepted(a) => a.id,
            Submission::Rejected(f) => panic!("{f:?}"),
        }
    };
    let err = submit(request(Operation::Check, &stmt, vec![dir("c", None)])).unwrap_err();
    assert!(matches!(&err, Error::Conflict(m) if m.contains("superseded")), "{err}");
    assert_eq!(e.count("SELECT count(*) FROM scans"), scans, "nothing was queued");
    // A scan that is never published records no check.
    let r = submit(request(Operation::Check, &newer, vec![dir("c", None)])).unwrap();
    assert!(scan::cancel_queued(&e.cat.conn, r.id).unwrap());
    assert_eq!(e.count("SELECT count(*) FROM bundle_checks"), 0);
}

#[test]
fn a_file_view_marks_the_links_of_a_bundle_that_occurs_there() {
    let e = env();
    crab(&e, "one");
    e.write("two/video.mp4", &big(1, BIG));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let one = declare(&e, "one", &CRAB);
    let two = declare(&e, "two", &["video.mp4"]);
    let marks = |path: &str| -> Vec<(String, bool, Option<String>, Option<String>)> {
        filestore::query::location_detail(&e.cat, path)
            .unwrap()
            .links
            .into_iter()
            .map(|l| (l.link.statement, l.applies, l.bundle_base, l.check.map(|c| c.state)))
            .collect()
    };
    // Each file shows every current link of its Blob; only the bundle
    // declared where the file is applies there.
    assert_eq!(marks("one/crab.mp4"), vec![(one.clone(), true, Some("one".into()), None), (two.clone(), false, None, None)]);
    assert_eq!(marks("two/video.mp4"), vec![(one.clone(), false, None, None), (two.clone(), true, Some("two".into()), None)]);

    // Moved, the bundle occurs at its new base once it is checked there.
    fs::create_dir(e.root.join("moved")).unwrap();
    fs::rename(e.root.join("one"), e.root.join("moved/one")).unwrap();
    e.scan(Operation::Verify, vec![dir("moved", None)]);
    assert_eq!(marks("moved/one/crab.mp4")[0], (one.clone(), false, None, None));
    check(&e, Operation::Verify, &one, "moved/one");
    assert_eq!(marks("moved/one/crab.mp4")[0], (one.clone(), true, Some("moved/one".into()), Some("intact".into())));
    // A file that is not verified shows no links: they are about content.
    e.write("moved/one/crab_meta.xml", b"<edited/>");
    e.scan(Operation::Check, vec![file("moved/one/crab_meta.xml")]);
    assert!(marks("moved/one/crab_meta.xml").is_empty());
    e.assert_rebuild_matches();
}

#[test]
fn a_damaged_bundle_stays_damaged_on_later_checks() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c", &CRAB);
    let mut mp4 = big(1, BIG);
    mp4[0] ^= 1;
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("c/crab.mp4"), &mp4).unwrap();

    let (_, c) = check(&e, Operation::Check, &stmt, "c");
    assert_eq!(state(&c), "damaged");
    assert_eq!(outcome(&c, "crab.mp4")["reason"], "the sampled content differs");
    // Untouched since: the Blob already ruled out there is not sampled
    // again, and the read says so.
    let (_, c) = check(&e, Operation::Check, &stmt, "c");
    assert_eq!(state(&c), "damaged", "{:#}", c.report);
    let p = outcome(&c, "crab.mp4");
    assert_eq!(p["outcome"], "changed");
    assert!(p["reason"].as_str().unwrap().starts_with("not compared again: a comparison at this file has already ruled out"), "{p}");
    // A byte appended: the size differs, which needs no sample.
    mp4.push(0);
    fs::write(e.root.join("c/crab.mp4"), &mp4).unwrap();
    let (_, c) = check(&e, Operation::Check, &stmt, "c");
    assert_eq!(state(&c), "damaged");
    assert_eq!(outcome(&c, "crab.mp4")["reason"], "the size differs");
    e.assert_rebuild_matches();
}

#[test]
fn a_bundle_found_damaged_by_a_full_read_is_not_made_plausible_by_a_sample() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c", &CRAB);
    // An edit between sampled blocks: samples cannot see it, a full read can.
    let mut mp4 = big(1, BIG);
    mp4[65536 + 10] ^= 0x55;
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("c/crab.mp4"), &mp4).unwrap();
    let (_, c) = check(&e, Operation::Verify, &stmt, "c");
    assert_eq!(state(&c), "damaged");
    assert!(outcome(&c, "crab.mp4")["found"].is_string());
    // A full read found other content there: the bundle's Blob is not
    // sampled until the next full read, whatever happens to the file's
    // metadata meanwhile: nothing, a chmod, a new hard link.
    let found = e.state("c/crab.mp4").unwrap().blob;
    for change in ["none", "chmod", "link"] {
        match change {
            "chmod" => fs::set_permissions(e.root.join("c/crab.mp4"), fs::Permissions::from_mode(0o600)).unwrap(),
            "link" => fs::hard_link(e.root.join("c/crab.mp4"), e.root.join("crab-link.mp4")).unwrap(),
            _ => {}
        }
        let (_, c) = check(&e, Operation::Check, &stmt, "c");
        assert_eq!(state(&c), "damaged", "{change}: {:#}", c.report);
        let p = outcome(&c, "crab.mp4");
        assert_eq!(p["outcome"], "changed");
        assert!(p["reason"].as_str().unwrap().contains("the last full read of this file recognized other content"), "{p}");
        let s = e.state("c/crab.mp4").unwrap();
        assert_eq!((s.content.as_str(), &s.blob), ("verified", &found), "{change}: the file is what the full read found");
    }
    // Rewritten in place to the bundle's bytes: a Check still does not
    // compare (`changed`, "not compared again"); a bundle Verify finds the
    // bundle intact.
    fs::write(e.root.join("c/crab.mp4"), big(1, BIG)).unwrap();
    let (_, c) = check(&e, Operation::Check, &stmt, "c");
    assert_eq!(state(&c), "damaged");
    assert!(outcome(&c, "crab.mp4")["reason"].as_str().unwrap().starts_with("not compared again"));
    let (_, c) = check(&e, Operation::Verify, &stmt, "c");
    assert_eq!(state(&c), "intact");
    e.assert_rebuild_matches();
}

#[test]
fn a_check_says_when_newer_evidence_exists_at_its_paths() {
    let e = env();
    crab(&e, "c");
    e.write("elsewhere/x.txt", b"x");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c", &CRAB);
    let row = statement_row(&e, &stmt);
    let newer = |e: &Env| -> bool {
        let latest = bundles::latest_checks(&e.cat.conn, row).unwrap();
        let at = bundles::latest_check_at(&e.cat.conn, row, b"c").unwrap().unwrap();
        let by_scan = bundles::check_of_scan(&e.cat.conn, at.scan).unwrap().unwrap();
        assert_eq!((latest[0].newer_evidence, by_scan.newer_evidence), (at.newer_evidence, at.newer_evidence));
        at.newer_evidence
    };
    let (_, c) = check(&e, Operation::Verify, &stmt, "c");
    assert!(!c.summary.newer_evidence);
    assert!(!newer(&e), "nothing after the check");
    e.scan(Operation::Inventory, vec![dir("elsewhere", None)]);
    assert!(!newer(&e), "a scan that observed none of the bundle's paths");

    // A plain Inventory of the base sees its files again, unchanged: not
    // newer evidence. A touched file is.
    e.scan(Operation::Inventory, vec![dir("c", Some(0))]);
    assert!(!newer(&e), "seen again, unchanged");
    touch(&e.root.join("c/crab_meta.xml"));
    e.scan(Operation::Inventory, vec![dir("c", Some(0))]);
    assert!(newer(&e));
    assert_eq!(bundles::latest_checks(&e.cat.conn, row).unwrap()[0].state, "intact", "what is stored is unchanged");
    // A new bundle check is the latest again.
    let (_, c) = check(&e, Operation::Check, &stmt, "c");
    assert!(!c.summary.newer_evidence && !newer(&e));
    // A plain Check of one listed file, which finds it changed.
    let mut mp4 = big(1, BIG);
    mp4[0] ^= 1;
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("c/crab.mp4"), &mp4).unwrap();
    e.scan(Operation::Check, vec![file("c/crab.mp4")]);
    assert!(newer(&e));
    let at = bundles::latest_check_at(&e.cat.conn, row, b"c").unwrap().unwrap();
    assert_eq!(at.state, "plausibly_intact", "the stored check is what it was");
    // The location view gives the same check, flag included.
    let loc = filestore::query::location_detail(&e.cat, "c/crab_meta.xml").unwrap();
    assert!(loc.links[0].check.as_ref().unwrap().newer_evidence);
    // A file that ends counts too: after a new check, delete one.
    check(&e, Operation::Check, &stmt, "c");
    assert!(!newer(&e));
    fs::remove_file(e.root.join("c/__ia_thumb.jpg")).unwrap();
    e.scan(Operation::Inventory, vec![dir("c", Some(0))]);
    assert!(newer(&e), "an occurrence ended after the check");
    e.assert_rebuild_matches();
}

#[test]
fn an_occurrence_that_ended_is_newer_evidence() {
    let e = env();
    e.write("c/a/x.txt", b"x-ray");
    e.write("c/b/y.txt", b"yankee");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c", &["a/x.txt", "b/y.txt"]);
    let (_, c) = check(&e, Operation::Verify, &stmt, "c");
    assert!(!c.summary.newer_evidence);
    // Only x's directory is listed again: x's occurrence ends, and no
    // other path of the bundle is observed.
    fs::remove_file(e.root.join("c/a/x.txt")).unwrap();
    e.scan(Operation::Inventory, vec![dir("c/a", Some(0))]);
    assert_eq!(e.ended("c/a/x.txt"), vec!["absent_in_listing"]);
    let at = bundles::latest_check_at(&e.cat.conn, statement_row(&e, &stmt), b"c").unwrap().unwrap();
    assert!(at.newer_evidence, "the end of an occurrence is evidence");
    e.assert_rebuild_matches();
}

#[test]
fn newer_evidence_finds_names_that_are_not_utf8_and_bundles_at_the_root() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let e = env();
    fs::create_dir_all(e.root.join("c")).unwrap();
    fs::write(e.root.join("c").join(OsStr::from_bytes(b"caf\xe9.txt")), b"cafe").unwrap();
    e.write("top.txt", b"top");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let in_c = declare(&e, "c", &["caf%E9.txt"]);
    let at_root = declare(&e, "", &["top.txt"]);
    for (stmt, base) in [(&in_c, "c"), (&at_root, "")] {
        let (_, c) = check(&e, Operation::Verify, stmt, base);
        assert_eq!(state(&c), "intact");
        assert!(!c.summary.newer_evidence);
    }
    touch(&e.root.join("c").join(OsStr::from_bytes(b"caf\xe9.txt")));
    touch(&e.root.join("top.txt"));
    e.scan(Operation::Inventory, vec![dir("", None)]);
    for (stmt, base) in [(&in_c, b"c".as_slice()), (&at_root, b"".as_slice())] {
        let at = bundles::latest_check_at(&e.cat.conn, statement_row(&e, stmt), base).unwrap().unwrap();
        assert!(at.newer_evidence, "{:?}", String::from_utf8_lossy(base));
    }
    e.assert_rebuild_matches();
}

#[test]
fn a_statement_lists_its_checks_and_the_files_that_hold_its_blobs() {
    let e = env();
    crab(&e, "one");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "one", &CRAB);
    let files = |e: &Env| -> Vec<Vec<String>> {
        links::detail(&e.cat.conn, &stmt).unwrap().lines.into_iter().map(|l| l.files).collect()
    };
    assert_eq!(files(&e), CRAB.map(|p| vec![format!("one/{p}")]), "where it was declared");
    assert!(links::list(&e.cat.conn, false, None).unwrap()[0].checks.is_empty());

    // A copy, checked: the bundle occurs at both bases.
    crab(&e, "two");
    check(&e, Operation::Verify, &stmt, "two");
    assert_eq!(files(&e), CRAB.map(|p| vec![format!("one/{p}"), format!("two/{p}")]));
    let listed = links::list(&e.cat.conn, false, None).unwrap();
    let checks: Vec<(&str, &str)> = listed[0].checks.iter().map(|c| (c.base.as_str(), c.state.as_str())).collect();
    assert_eq!(checks, vec![("two", "intact")]);
    assert_eq!(links::detail(&e.cat.conn, &stmt).unwrap().statement.checks.len(), 1);

    // A file that holds other content now holds the Blob no more.
    e.write("one/crab_meta.xml", b"<edited/>");
    e.scan(Operation::Check, vec![file("one/crab_meta.xml")]);
    assert_eq!(files(&e)[2], vec!["two/crab_meta.xml"]);
    // Withdrawn, it keeps its checks.
    links::withdraw(&e.cat.conn, &stmt).unwrap();
    assert!(links::list(&e.cat.conn, false, None).unwrap().is_empty());
    assert_eq!(links::list(&e.cat.conn, true, None).unwrap()[0].checks.len(), 1);
    e.assert_rebuild_matches();
}

fn last_op(e: &Env) -> (String, Value) {
    e.cat
        .conn
        .query_row("SELECT kind, changes FROM semantic_ops ORDER BY id DESC LIMIT 1", [], |r| {
            Ok((r.get::<_, String>(0)?, serde_json::from_str(&r.get::<_, String>(1)?).unwrap()))
        })
        .unwrap()
}

fn bundle_proposals_at(e: &Env, base: &str) -> usize {
    filestore::advise::suggestions(&e.cat)
        .unwrap()
        .into_iter()
        .filter(|s| s.advisor == "bundle-checks")
        .filter(|s| matches!(&s.action, filestore::advise::Action::Scan { targets, .. } if targets[0].path == base))
        .count()
}

#[test]
fn a_check_at_the_wrong_directory_can_be_dismissed() {
    let e = env();
    e.write("archive/ia/crab/a.txt", b"alpha");
    e.write("archive/ia/crab/b.txt", b"bravo");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "archive/ia/crab", &["a.txt", "b.txt"]);
    let row = statement_row(&e, &stmt);
    // Checked at the parent by mistake: every path missing there.
    let (wrong, c) = check(&e, Operation::Check, &stmt, "archive/ia");
    assert_eq!(state(&c), "damaged");
    let (right, _) = check(&e, Operation::Verify, &stmt, "archive/ia/crab");
    let at = |e: &Env| -> Vec<(String, String, bool)> {
        bundles::latest_checks(&e.cat.conn, row).unwrap().into_iter().map(|c| (c.base, c.state, c.dismissed)).collect()
    };
    assert_eq!(at(&e), vec![("archive/ia".into(), "damaged".into(), false), ("archive/ia/crab".into(), "intact".into(), false)]);

    // Only the latest check at a base, of a current bundle, is dismissed.
    let err = bundles::dismiss_check(&e.cat.conn, &stmt, "archive/ia", right.scan_id).unwrap_err();
    assert!(matches!(&err, Error::Conflict(m) if m.contains(&format!("is scan #{}", wrong.scan_id))), "{err}");
    // Nor a healthy one: it would hide later damage there.
    let err = bundles::dismiss_check(&e.cat.conn, &stmt, "archive/ia/crab", right.scan_id).unwrap_err();
    assert!(matches!(&err, Error::Conflict(m) if m.contains("is intact: only a damaged or unresolved check")), "{err}");
    let err = bundles::dismiss_check(&e.cat.conn, &stmt, "archive", wrong.scan_id).unwrap_err();
    assert!(matches!(err, Error::NotFound(_)), "{err}");
    let ops = e.count("SELECT count(*) FROM semantic_ops");
    assert!(bundles::dismiss_check(&e.cat.conn, &stmt, "archive/ia", wrong.scan_id).unwrap().is_some());
    assert_eq!(at(&e)[0], ("archive/ia".into(), "damaged".into(), true), "the check stays, marked dismissed");
    let (kind, changes) = last_op(&e);
    assert_eq!(kind, "dismiss_bundle_check");
    assert_eq!(
        changes,
        json!([{"entity": {"bundle": stmt, "base": "archive/ia"}, "before": null, "after": {"scan": wrong.scan_id}}])
    );
    // Again: nothing changes, nothing is logged.
    assert!(bundles::dismiss_check(&e.cat.conn, &stmt, "archive/ia", wrong.scan_id).unwrap().is_none());
    assert_eq!(e.count("SELECT count(*) FROM semantic_ops"), ops + 1);
    // The stored check and its report are untouched, and a rebuild gives
    // the same projection with the dismissal in place.
    let detail = bundles::check_detail(&e.cat.conn, wrong.scan_id).unwrap();
    assert_eq!((detail.summary.state.as_str(), detail.summary.dismissed), ("damaged", true));
    e.assert_rebuild_matches();
    assert!(at(&e)[0].2, "still dismissed after a rebuild");

    // A file at a bundle path there: the bundle does not occur there for the
    // file's view, and nothing is proposed there.
    e.write("archive/ia/a.txt", b"alpha");
    e.scan(Operation::Verify, vec![dir("archive/ia", Some(0))]);
    assert_eq!(bundle_proposals_at(&e, "archive/ia"), 0, "dismissed: nothing proposed there");
    let marks = |e: &Env| -> Vec<(bool, Option<String>)> {
        filestore::query::location_detail(&e.cat, "archive/ia/a.txt")
            .unwrap()
            .links
            .into_iter()
            .map(|l| (l.applies, l.bundle_base))
            .collect()
    };
    assert_eq!(marks(&e), vec![(false, None)]);

    // Checked there again: the new check is not covered, the base shows.
    let (again, c) = check(&e, Operation::Check, &stmt, "archive/ia");
    assert_eq!((state(&c), c.summary.dismissed), ("damaged", false));
    assert_eq!(at(&e)[0], ("archive/ia".into(), "damaged".into(), false));
    assert_eq!(marks(&e), vec![(true, Some("archive/ia".into()))]);
    // Dismissed again, then undone: shown again.
    assert!(bundles::dismiss_check(&e.cat.conn, &stmt, "archive/ia", again.scan_id).unwrap().is_some());
    let (_, changes) = last_op(&e);
    assert_eq!(changes[0]["before"], json!({"scan": wrong.scan_id}));
    assert!(bundles::undo_dismissal(&e.cat.conn, &stmt, "archive/ia").unwrap().is_some());
    let (kind, changes) = last_op(&e);
    assert_eq!(kind, "undo_bundle_check_dismissal");
    assert_eq!(changes, json!([{"entity": {"bundle": stmt, "base": "archive/ia"}, "before": {"scan": again.scan_id}, "after": null}]));
    assert!(!at(&e)[0].2);
    assert!(bundles::undo_dismissal(&e.cat.conn, &stmt, "archive/ia").unwrap().is_none(), "nothing to undo");
    // Only a current bundle's check is dismissed.
    links::withdraw(&e.cat.conn, &stmt).unwrap();
    let err = bundles::dismiss_check(&e.cat.conn, &stmt, "archive/ia", again.scan_id).unwrap_err();
    assert!(matches!(err, Error::Conflict(_)), "{err}");
    e.assert_rebuild_matches();
}
