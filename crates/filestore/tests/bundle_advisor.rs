//! The bundle advisor (`bundle-checks`): a bundle Check at a base where
//! newer evidence exists, a bundle Verify where the latest check is
//! unresolved, and nothing at a base the bundle left. IMPLEMENTATION.md
//! 1.11 gives the rules.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use common::{Env, big, dir, env, file};
use filestore::advise::{self, Action, Suggestion};
use filestore::links::{self, Submission};
use filestore::scan::{self, NoHooks, Operation, ScanRequest, TargetKind};
use filestore::{Error, bundles};

const BIG: usize = 2 * 1024 * 1024;

/// The item of DESIGN.md §12.4, small: one file over 1 MiB.
fn crab(e: &Env, base: &str) {
    e.write(&format!("{base}/crab.mp4"), &big(1, BIG));
    e.write(&format!("{base}/crab_meta.xml"), b"<metadata/>");
    e.write(&format!("{base}/__ia_thumb.jpg"), b"thumb");
}

fn declare(e: &Env, base: &str) -> String {
    let text = format!(
        "{{\"filestore_links\": 1, \"submitter\": {{\"name\": \"test\", \"version\": \"1\", \"configuration\": \"c\"}}, \"base\": \"{base}\", \"bundle\": true}}
{{\"path\": \"crab.mp4\"}}
{{\"path\": \"crab_meta.xml\"}}
{{\"path\": \"__ia_thumb.jpg\"}}"
    );
    match links::submit(&e.cat.conn, &text).unwrap() {
        Submission::Accepted(a) => a.id,
        Submission::Rejected(r) => panic!("{}", r.message()),
    }
}

/// Check bundle `stmt` at `base` directly, not through a suggestion.
fn check(e: &Env, operation: Operation, stmt: &str, base: &str) -> String {
    let req = ScanRequest { operation, targets: vec![dir(base, None)], extractors: vec![], bundle: Some(stmt.into()) };
    let r = scan::submit(&e.cat.conn, &req, None).unwrap();
    scan::run(&e.cat, r.id, &NoHooks).unwrap();
    bundles::check_detail(&e.cat.conn, r.id).unwrap().summary.state
}

fn proposals(e: &Env) -> Vec<Suggestion> {
    advise::suggestions(&e.cat).unwrap().into_iter().filter(|s| s.advisor == "bundle-checks").collect()
}

/// The proposals as (operation, base, bundle).
fn proposed(e: &Env) -> Vec<(Operation, String, String)> {
    proposals(e)
        .iter()
        .map(|s| {
            let Action::Scan { operation, targets, extractors, bundle } = &s.action else { panic!("{:?}", s.action) };
            assert!(extractors.is_empty());
            assert_eq!(targets.len(), 1);
            assert_eq!((targets[0].kind, targets[0].depth), (TargetKind::Dir, None));
            (*operation, targets[0].path.clone(), bundle.clone().expect("names its bundle"))
        })
        .collect()
}

/// Accept the one proposal, run its scan, and return the state it found.
fn accept(e: &Env) -> String {
    let s = proposals(e).pop().expect("a proposal");
    let r = advise::accept_scan(&e.cat, &s.id).unwrap();
    scan::run(&e.cat, r.id, &NoHooks).unwrap();
    bundles::check_detail(&e.cat.conn, r.id).unwrap().summary.state
}

fn touch_later(e: &Env, rel: &str) {
    let f = fs::File::options().write(true).open(e.root.join(rel)).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
}

#[test]
fn a_bundle_whose_checks_are_current_gets_nothing() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c");
    assert!(proposed(&e).is_empty(), "declared, never checked, nothing seen since");
    assert_eq!(check(&e, Operation::Verify, &stmt, "c"), "intact");
    assert!(proposed(&e).is_empty());
    assert_eq!(check(&e, Operation::Check, &stmt, "c"), "plausibly_intact");
    assert!(proposed(&e).is_empty(), "plausibly intact is no reason to propose anything");
    // A scan that sees other paths only.
    e.write("elsewhere/x.txt", b"x");
    e.scan(Operation::Inventory, vec![dir("elsewhere", None)]);
    assert!(proposed(&e).is_empty());
}

#[test]
fn newer_evidence_since_the_declaration_proposes_a_check() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c");
    let seq = e.count("SELECT max(publication_seq) FROM scans");
    // Seeing the files again unchanged is not newer evidence.
    e.scan(Operation::Inventory, vec![dir("c", Some(0))]);
    assert!(proposed(&e).is_empty());
    touch_later(&e, "c/crab_meta.xml");
    e.scan(Operation::Inventory, vec![dir("c", Some(0))]);
    assert_eq!(proposed(&e), vec![(Operation::Check, "c".into(), stmt.clone())]);
    let s = proposals(&e).pop().unwrap();
    assert_eq!(s.priority, 5);
    assert!(s.title.contains(&stmt[..13]) && s.title.contains("at /c") && s.title.contains("since its declaration"), "{}", s.title);
    assert!(s.reason.contains(&format!("publication #{seq}")) && s.reason.contains("by test"), "{}", s.reason);
    let paths: Vec<(&str, &str)> = s.evidence.iter().map(|x| (x.path.as_str(), x.detail.as_str())).collect();
    let now = format!("changed in publication #{}", seq + 2);
    assert_eq!(paths, vec![("c/crab_meta.xml", now.as_str())], "only the file that changed");
    assert_eq!(s.evidence_total, 1);
    // The same proposal keeps its ID; accepted, it checks the bundle.
    assert_eq!(proposals(&e).pop().unwrap().id, s.id);
    assert_eq!(accept(&e), "plausibly_intact");
    assert!(proposed(&e).is_empty(), "the check is current");
    e.assert_rebuild_matches();
}

#[test]
fn newer_evidence_since_the_latest_check_proposes_a_check_and_damage_then_nothing() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c");
    assert_eq!(check(&e, Operation::Verify, &stmt, "c"), "intact");
    let check_seq = e.count("SELECT max(publication_seq) FROM scans");
    // A file edited in place, then found changed by a plain Check.
    let mut mp4 = big(1, BIG);
    mp4[0] ^= 1;
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(e.root.join("c/crab.mp4"), &mp4).unwrap();
    e.scan(Operation::Check, vec![file("c/crab.mp4")]);
    assert_eq!(e.state("c/crab.mp4").unwrap().content, "changed");
    assert_eq!(proposed(&e), vec![(Operation::Check, "c".into(), stmt.clone())]);
    let s = proposals(&e).pop().unwrap();
    assert!(s.reason.contains(&format!("(publication #{check_seq})")), "{}", s.reason);
    assert_eq!(s.evidence.len(), 1, "only the path seen since");
    assert_eq!(s.evidence[0].path, "c/crab.mp4");

    // Accepting queues a bundle Check of the base, with its provenance.
    let r = advise::accept_scan(&e.cat, &s.id).unwrap();
    let (bundle, advisor, accepted, targets): (Option<String>, String, String, String) = e
        .cat
        .conn
        .query_row(
            "SELECT b.public_id, p.advisor, p.suggestion_id, s.targets FROM scans s
             JOIN action_provenance p ON p.id = s.provenance_id
             LEFT JOIN link_statements b ON b.id = s.bundle_statement_id WHERE s.id = ?1",
            [r.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!((bundle.as_deref(), advisor.as_str(), accepted.as_str()), (Some(stmt.as_str()), "bundle-checks", s.id.as_str()));
    assert_eq!(targets, r#"[{"path":"c","kind":"dir"}]"#);
    let proposal: String = e.cat.conn.query_row("SELECT proposal FROM action_provenance ORDER BY id DESC LIMIT 1", [], |r| r.get(0)).unwrap();
    assert!(proposal.contains(&format!("\"bundle\":\"{stmt}\"")), "{proposal}");
    scan::run(&e.cat, r.id, &NoHooks).unwrap();
    assert_eq!(bundles::check_detail(&e.cat.conn, r.id).unwrap().summary.state, "damaged");
    // Damaged with nothing newer: no scan repairs that.
    assert!(proposed(&e).is_empty());
    // A stale suggestion is refused.
    assert!(matches!(advise::accept_scan(&e.cat, &s.id), Err(Error::Conflict(_))));
    // Damaged and seen again: checked again.
    touch_later(&e, "c/crab_meta.xml");
    e.scan(Operation::Inventory, vec![dir("c", Some(0))]);
    assert_eq!(proposed(&e), vec![(Operation::Check, "c".into(), stmt.clone())]);
    e.assert_rebuild_matches();
}

#[test]
fn an_unresolved_check_proposes_a_verify() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c");
    let meta = e.root.join("c/crab_meta.xml");
    fs::set_permissions(&meta, fs::Permissions::from_mode(0o000)).unwrap();
    let state = check(&e, Operation::Check, &stmt, "c");
    fs::set_permissions(&meta, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(state, "unresolved");
    assert_eq!(proposed(&e), vec![(Operation::Verify, "c".into(), stmt.clone())]);
    let s = proposals(&e).pop().unwrap();
    assert!(s.title.contains("latest check is unresolved"), "{}", s.title);
    assert_eq!(s.evidence.len(), 1);
    assert_eq!(s.evidence[0].path, "c/crab_meta.xml");
    assert!(!s.evidence[0].detail.is_empty() && s.evidence[0].detail != "unresolved", "the report's reason: {:?}", s.evidence[0]);
    assert_eq!(accept(&e), "intact", "access restored");
    assert!(proposed(&e).is_empty());
    e.assert_rebuild_matches();
}

#[test]
fn a_base_the_bundle_moved_away_from_is_not_proposed_for_ever() {
    let e = env();
    crab(&e, "mirror/crab");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "mirror/crab");
    assert_eq!(check(&e, Operation::Verify, &stmt, "mirror/crab"), "intact");
    fs::create_dir_all(e.root.join("archive/ia")).unwrap();
    fs::rename(e.root.join("mirror/crab"), e.root.join("archive/ia/crab")).unwrap();
    e.scan(Operation::Inventory, vec![dir("", None)]);

    // The files there ended: check the bundle there once.
    assert_eq!(proposed(&e), vec![(Operation::Check, "mirror/crab".into(), stmt.clone())]);
    let s = proposals(&e).pop().unwrap();
    assert!(
        s.evidence.iter().all(|x| x.detail.starts_with("gone since publication") && x.detail.ends_with("a directory above it was removed or replaced")),
        "{:?}",
        s.evidence
    );
    // The base is gone: its paths cannot be decided, which no Verify
    // changes; nothing of the bundle is there, so nothing is proposed.
    assert_eq!(accept(&e), "unresolved");
    assert!(proposed(&e).is_empty(), "no Verify of a base the bundle left");
    // Checked where it is now.
    assert_eq!(check(&e, Operation::Check, &stmt, "archive/ia/crab"), "plausibly_intact");
    assert!(proposed(&e).is_empty());

    // Moved again: the base it was checked at is left the same way.
    fs::create_dir_all(e.root.join("later")).unwrap();
    fs::rename(e.root.join("archive/ia/crab"), e.root.join("later/crab")).unwrap();
    e.scan(Operation::Inventory, vec![dir("", None)]);
    assert_eq!(proposed(&e), vec![(Operation::Check, "archive/ia/crab".into(), stmt.clone())]);
    assert_eq!(accept(&e), "unresolved");
    assert!(proposed(&e).is_empty());

    // Where an empty directory is left, a check finds every path missing:
    // damaged, and no scan repairs that.
    let other = {
        crab(&e, "box/item");
        e.scan(Operation::Verify, vec![dir("box", None)]);
        declare(&e, "box/item")
    };
    for f in ["crab.mp4", "crab_meta.xml", "__ia_thumb.jpg"] {
        fs::remove_file(e.root.join("box/item").join(f)).unwrap();
    }
    e.scan(Operation::Inventory, vec![dir("box", None)]);
    assert_eq!(proposed(&e), vec![(Operation::Check, "box/item".into(), other.clone())]);
    assert_eq!(accept(&e), "damaged");
    assert!(proposed(&e).is_empty());
    e.assert_rebuild_matches();
}

#[test]
fn a_bundle_left_before_its_first_check_is_checked_there_once() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c");
    fs::rename(e.root.join("c"), e.root.join("d")).unwrap();
    e.scan(Operation::Inventory, vec![dir("", None)]);
    assert_eq!(proposed(&e), vec![(Operation::Check, "c".into(), stmt.clone())]);
    assert_eq!(accept(&e), "unresolved");
    assert!(proposed(&e).is_empty());
}

#[test]
fn only_current_bundles_are_proposed() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c");
    touch_later(&e, "c/crab_meta.xml");
    e.scan(Operation::Inventory, vec![dir("c", Some(0))]);
    assert_eq!(proposed(&e).len(), 1);
    links::withdraw(&e.cat.conn, &stmt).unwrap();
    assert!(proposed(&e).is_empty());
}

#[test]
fn bundle_proposals_rank_below_content_in_doubt_and_above_thumbnails() {
    use advise::priority;
    // Against every advisor's declared priority, not only those that fire.
    let (bundle, backfill) = (priority::BUNDLE_CHECKS, priority::THUMBNAIL_BACKFILL);
    for p in priority::CONTENT_IN_DOUBT {
        assert!(p < bundle, "an advisor about content in doubt has priority {p}");
    }
    assert!(bundle < backfill);
    // And a bundle proposal carries it.
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    declare(&e, "c");
    touch_later(&e, "c/crab_meta.xml");
    e.scan(Operation::Inventory, vec![dir("c", Some(0))]);
    let all = advise::suggestions(&e.cat).unwrap();
    let rank = |advisor: &str| all.iter().position(|s| s.advisor == advisor).unwrap_or_else(|| panic!("{advisor}: {all:?}"));
    assert!(rank("modified-files") < rank("bundle-checks"));
    assert_eq!(all[rank("bundle-checks")].priority, priority::BUNDLE_CHECKS);
}

#[test]
fn proposing_bundle_checks_writes_nothing_and_runs_nothing() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c");
    let meta = e.root.join("c/crab_meta.xml");
    fs::set_permissions(&meta, fs::Permissions::from_mode(0o000)).unwrap();
    check(&e, Operation::Check, &stmt, "c");
    fs::set_permissions(&meta, fs::Permissions::from_mode(0o644)).unwrap();
    crab(&e, "d");
    e.scan(Operation::Verify, vec![dir("d", None)]);
    declare(&e, "d");
    touch_later(&e, "d/crab_meta.xml");
    e.scan(Operation::Inventory, vec![dir("d", Some(0))]);
    assert_eq!(proposed(&e).len(), 2, "a Verify at c and a Check at d: {:?}", proposed(&e));
    let scans = e.count("SELECT count(*) FROM scans");
    let changes = e.cat.conn.total_changes();
    advise::suggestions(&e.cat).unwrap();
    assert_eq!(e.cat.conn.total_changes(), changes);
    assert_eq!(e.count("SELECT count(*) FROM scans"), scans, "nothing queued");
    assert_eq!(e.count("SELECT count(*) FROM scans WHERE state != 'closed'"), 0);
}

#[test]
fn a_bundle_that_names_its_blobs_counts_from_the_publication_before_it() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let blob = e.state("c/crab_meta.xml").unwrap().blob.unwrap();
    // No path is resolved, so the statement records no publication.
    let text = format!(
        "{{\"filestore_links\": 1, \"submitter\": {{\"name\": \"t\", \"version\": \"1\", \"configuration\": \"c\"}}, \"base\": \"c\", \"bundle\": true}}\n{{\"path\": \"crab_meta.xml\", \"blob\": \"{blob}\"}}"
    );
    let stmt = match links::submit(&e.cat.conn, &text).unwrap() {
        Submission::Accepted(a) => {
            assert_eq!(a.evaluated_seq, None);
            a.id
        }
        Submission::Rejected(r) => panic!("{}", r.message()),
    };
    assert!(proposed(&e).is_empty(), "the Verify before the declaration is not newer evidence");
    touch_later(&e, "c/crab_meta.xml");
    e.scan(Operation::Inventory, vec![dir("c", Some(0))]);
    assert_eq!(proposed(&e), vec![(Operation::Check, "c".into(), stmt)]);
}

#[test]
fn a_superseded_bundle_is_not_proposed() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let old = declare(&e, "c");
    let text = format!(
        "{{\"filestore_links\": 1, \"submitter\": {{\"name\": \"test\", \"version\": \"1\", \"configuration\": \"c\"}}, \"base\": \"c\", \"bundle\": true, \"replaces\": \"{old}\"}}\n{{\"path\": \"crab_meta.xml\"}}"
    );
    let new = match links::submit(&e.cat.conn, &text).unwrap() {
        Submission::Accepted(a) => a.id,
        Submission::Rejected(r) => panic!("{}", r.message()),
    };
    touch_later(&e, "c/crab_meta.xml");
    e.scan(Operation::Inventory, vec![dir("c", Some(0))]);
    assert_eq!(proposed(&e), vec![(Operation::Check, "c".into(), new)], "only the bundle that replaced it");
}

/// Declare a bundle of `paths` under `base`.
fn declare_paths(e: &Env, base: &str, paths: &[&str]) -> String {
    let mut text = format!(
        "{{\"filestore_links\": 1, \"submitter\": {{\"name\": \"test\", \"version\": \"1\", \"configuration\": \"c\"}}, \"base\": \"{base}\", \"bundle\": true}}"
    );
    for p in paths {
        text.push_str(&format!("\n{{\"path\": \"{p}\"}}"));
    }
    match links::submit(&e.cat.conn, &text).unwrap() {
        Submission::Accepted(a) => a.id,
        Submission::Rejected(r) => panic!("{}", r.message()),
    }
}

/// Accept every bundle proposal, round after round, until none is left;
/// the number of rounds that had proposals.
fn settle(e: &Env) -> usize {
    for round in 0..6 {
        let props = proposals(e);
        if props.is_empty() {
            return round;
        }
        for s in props {
            // Another acceptance this round may have made it stale.
            if let Ok(r) = advise::accept_scan(&e.cat, &s.id) {
                scan::run(&e.cat, r.id, &NoHooks).unwrap();
            }
        }
    }
    panic!("still proposing after 6 rounds: {:?}", proposed(e));
}

fn newer_at(e: &Env, stmt: &str, base: &str) -> bool {
    let row: i64 = e.cat.conn.query_row("SELECT id FROM link_statements WHERE public_id = ?1", [stmt], |r| r.get(0)).unwrap();
    bundles::latest_check_at(&e.cat.conn, row, base.as_bytes()).unwrap().unwrap().newer_evidence
}

/// x holds a.txt and a file over 1 MiB below x/sub: sampled by a Check.
fn nested(e: &Env) {
    e.write("x/a.txt", b"alpha");
    e.write("x/sub/c.txt", b"charlie");
    e.write("x/sub/big.bin", &big(7, BIG));
}

#[test]
fn nested_bundles_converge() {
    let e = env();
    nested(&e);
    e.scan(Operation::Verify, vec![dir("", None)]);
    let outer = declare_paths(&e, "x", &["a.txt", "sub/c.txt", "sub/big.bin"]);
    let inner = declare_paths(&e, "x/sub", &["c.txt", "big.bin"]);
    // A check of one observes the other's files: that is no reason to
    // check the other.
    assert_eq!(check(&e, Operation::Check, &outer, "x"), "plausibly_intact");
    assert_eq!(check(&e, Operation::Check, &inner, "x/sub"), "plausibly_intact");
    assert_eq!(settle(&e), 0, "nothing changed");
    // A file of both is touched: each is checked once, and that is all.
    touch_later(&e, "x/sub/big.bin");
    e.scan(Operation::Inventory, vec![dir("x", None)]);
    assert_eq!(proposed(&e).len(), 2);
    assert!(settle(&e) <= 1, "converges within a round");
    assert!(!newer_at(&e, &outer, "x") && !newer_at(&e, &inner, "x/sub"));
    e.assert_rebuild_matches();
}

#[test]
fn two_bundles_at_one_base_converge() {
    let e = env();
    nested(&e);
    e.scan(Operation::Verify, vec![dir("", None)]);
    let one = declare_paths(&e, "x", &["a.txt", "sub/big.bin"]);
    let two = declare_paths(&e, "x", &["a.txt", "sub/c.txt", "sub/big.bin"]);
    check(&e, Operation::Check, &one, "x");
    check(&e, Operation::Verify, &two, "x");
    assert_eq!(settle(&e), 0);
    touch_later(&e, "x/sub/big.bin");
    touch_later(&e, "x/a.txt");
    e.scan(Operation::Inventory, vec![dir("x", None)]);
    assert_eq!(proposed(&e).len(), 2);
    assert!(settle(&e) <= 1);
    e.assert_rebuild_matches();
}

#[test]
fn a_root_bundle_with_nested_ones_converges() {
    let e = env();
    nested(&e);
    e.write("top.txt", b"top");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let root = declare_paths(&e, "", &["top.txt", "x/a.txt", "x/sub/c.txt", "x/sub/big.bin"]);
    let x = declare_paths(&e, "x", &["a.txt", "sub/big.bin"]);
    let sub = declare_paths(&e, "x/sub", &["c.txt", "big.bin"]);
    for (stmt, base) in [(&root, ""), (&x, "x"), (&sub, "x/sub")] {
        check(&e, Operation::Check, stmt, base);
    }
    assert_eq!(settle(&e), 0);
    touch_later(&e, "x/sub/big.bin");
    e.scan(Operation::Inventory, vec![dir("", None)]);
    assert_eq!(proposed(&e).len(), 3);
    assert!(settle(&e) <= 1);
    e.assert_rebuild_matches();
}

#[test]
fn a_verify_of_an_unchanged_tree_is_no_newer_evidence() {
    let e = env();
    crab(&e, "c");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "c");
    assert_eq!(check(&e, Operation::Verify, &stmt, "c"), "intact");
    e.scan(Operation::Verify, vec![dir("", None)]);
    e.scan(Operation::Check, vec![dir("", None)]);
    e.scan(Operation::Inventory, vec![dir("", None)]);
    assert!(!newer_at(&e, &stmt, "c"), "every file read, sampled, and listed again, unchanged");
    assert!(proposed(&e).is_empty());
}

#[test]
fn each_kind_of_change_is_newer_evidence() {
    /// What is done to the tree, and the scan that sees it.
    type Change = (&'static str, fn(&Env));
    let changes: [Change; 4] = [
        ("an edit, then a plain Check", |e| {
            let mut mp4 = big(1, BIG);
            mp4[0] ^= 1;
            std::thread::sleep(std::time::Duration::from_millis(10));
            fs::write(e.root.join("c/crab.mp4"), &mp4).unwrap();
            e.scan(Operation::Check, vec![file("c/crab.mp4")]);
        }),
        ("a deletion, then an Inventory", |e| {
            fs::remove_file(e.root.join("c/__ia_thumb.jpg")).unwrap();
            e.scan(Operation::Inventory, vec![dir("c", Some(0))]);
        }),
        ("a touch, then an Inventory", |e| {
            touch_later(e, "c/crab.mp4");
            e.scan(Operation::Inventory, vec![dir("c", Some(0))]);
        }),
        ("a chmod, then an Inventory", |e| {
            fs::set_permissions(e.root.join("c/crab_meta.xml"), fs::Permissions::from_mode(0o600)).unwrap();
            e.scan(Operation::Inventory, vec![dir("c", Some(0))]);
        }),
    ];
    for (what, change) in changes {
        let e = env();
        crab(&e, "c");
        e.scan(Operation::Verify, vec![dir("", None)]);
        let stmt = declare(&e, "c");
        assert_eq!(check(&e, Operation::Verify, &stmt, "c"), "intact");
        change(&e);
        assert!(newer_at(&e, &stmt, "c"), "{what}");
        assert_eq!(proposed(&e), vec![(Operation::Check, "c".into(), stmt.clone())], "{what}");
        assert!(settle(&e) <= 1, "{what}");
        e.assert_rebuild_matches();
    }
}

#[test]
fn a_base_checked_after_the_bundle_left_but_before_an_inventory_gets_no_verify() {
    let e = env();
    crab(&e, "mirror/crab");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare(&e, "mirror/crab");
    fs::create_dir_all(e.root.join("archive")).unwrap();
    fs::rename(e.root.join("mirror/crab"), e.root.join("archive/crab")).unwrap();
    // Checked where it was declared, before any Inventory noticed the move:
    // the base cannot be opened, and the files there are still current.
    assert_eq!(check(&e, Operation::Check, &stmt, "mirror/crab"), "unresolved");
    assert!(e.state("mirror/crab/crab.mp4").is_some(), "no listing has shown it gone");
    assert!(proposed(&e).is_empty(), "no Verify of a base that cannot be opened: {:?}", proposed(&e));
    let all = advise::suggestions(&e.cat).unwrap();
    assert!(all.iter().any(|s| s.advisor == "listing-gaps"), "the listing that failed is proposed: {all:?}");
    // An Inventory settles it: the files ended, checked once, then nothing.
    e.scan(Operation::Inventory, vec![dir("", None)]);
    assert!(settle(&e) <= 1);
    assert!(proposed(&e).is_empty());
}

#[test]
fn an_unresolved_check_of_a_base_that_was_opened_still_proposes_a_verify() {
    // The base itself was listed; a directory below it could not be.
    let e = env();
    e.write("c/a.txt", b"alpha");
    e.write("c/sub/b.txt", b"bravo");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare_paths(&e, "c", &["a.txt", "sub/b.txt"]);
    let sub = e.root.join("c/sub");
    fs::set_permissions(&sub, fs::Permissions::from_mode(0o000)).unwrap();
    let state = check(&e, Operation::Check, &stmt, "c");
    fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(state, "unresolved");
    assert_eq!(proposed(&e), vec![(Operation::Verify, "c".into(), stmt)]);
}

/// c/a.txt edited to another size after `old` was declared, verified as
/// what it is now; `old` checked there: damaged.
fn damaged_by_an_edit(e: &Env) -> String {
    e.write("c/a.txt", b"alpha");
    e.write("c/b.txt", b"bravo");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let old = declare_paths(e, "c", &["a.txt", "b.txt"]);
    std::thread::sleep(std::time::Duration::from_millis(10));
    e.write("c/a.txt", b"alpha, edited");
    e.scan(Operation::Verify, vec![dir("", None)]);
    assert_eq!(check(e, Operation::Check, &old, "c"), "damaged");
    old
}

#[test]
fn a_damaged_bundle_is_not_proposed_again_after_a_verify_of_an_unchanged_tree() {
    let e = env();
    let old = damaged_by_an_edit(&e);
    assert_eq!(settle(&e), 0);
    // The Verify reads a.txt again, as what it was; the Blob the check
    // ruled out there was ruled out already by the last full read.
    e.scan(Operation::Verify, vec![dir("", None)]);
    assert!(proposed(&e).is_empty(), "{:?}", proposed(&e));
    assert!(!newer_at(&e, &old, "c"));
    e.assert_rebuild_matches();
}

#[test]
fn bundles_at_one_base_that_expect_different_content_converge() {
    let e = env();
    let old = damaged_by_an_edit(&e);
    let new = declare_paths(&e, "c", &["a.txt", "b.txt"]);
    assert_eq!(check(&e, Operation::Check, &new, "c"), "intact");
    assert_eq!(check(&e, Operation::Check, &old, "c"), "damaged");
    // `old`'s Blob for a.txt was ruled out there by the last full read:
    // the size mismatch that rules it out again changes nothing.
    assert!(!newer_at(&e, &new, "c"));
    assert_eq!(settle(&e), 0);
    e.scan(Operation::Verify, vec![dir("", None)]);
    assert!(proposed(&e).is_empty(), "{:?}", proposed(&e));
    e.assert_rebuild_matches();
}

#[test]
fn bundles_that_expect_different_content_in_a_large_file_converge() {
    // The file is over 1 MiB, so a Check samples it rather than read it.
    let e = env();
    e.write("x/a.txt", b"alpha");
    e.write("x/big.bin", &big(7, BIG));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let one = declare_paths(&e, "x", &["a.txt", "big.bin"]);
    std::thread::sleep(std::time::Duration::from_millis(10));
    e.write("x/big.bin", &big(8, BIG + 100));
    e.scan(Operation::Verify, vec![dir("", None)]);
    let two = declare_paths(&e, "x", &["a.txt", "big.bin"]);
    assert_eq!(check(&e, Operation::Check, &two, "x"), "plausibly_intact");
    assert_eq!(check(&e, Operation::Check, &one, "x"), "damaged");
    assert!(!newer_at(&e, &two, "x"), "ruling out what the last full read ruled out is no change");
    assert_eq!(settle(&e), 0);
    for _ in 0..2 {
        e.scan(Operation::Verify, vec![dir("", None)]);
        e.scan(Operation::Check, vec![dir("", None)]);
        assert!(proposed(&e).is_empty(), "{:?}", proposed(&e));
        assert!(!newer_at(&e, &one, "x") && !newer_at(&e, &two, "x"));
    }
    e.assert_rebuild_matches();
}

#[test]
fn a_base_that_could_not_be_listed_gets_its_verify_once_it_is_listed_again() {
    let e = env();
    e.write("c/a.txt", b"alpha");
    e.write("c/b.txt", b"bravo");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let stmt = declare_paths(&e, "c", &["a.txt", "b.txt"]);
    assert_eq!(check(&e, Operation::Verify, &stmt, "c"), "intact");
    let c = e.root.join("c");
    fs::set_permissions(&c, fs::Permissions::from_mode(0o000)).unwrap();
    let state = check(&e, Operation::Check, &stmt, "c");
    fs::set_permissions(&c, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(state, "unresolved");
    assert!(proposed(&e).is_empty(), "no Verify while the base shows unlistable: {:?}", proposed(&e));
    // Access restored; the Inventory that `listing-gaps` proposes lists it.
    e.scan(Operation::Inventory, vec![dir("c", Some(0))]);
    assert_eq!(proposed(&e), vec![(Operation::Verify, "c".into(), stmt.clone())]);
    assert_eq!(accept(&e), "intact");
    assert!(proposed(&e).is_empty());
    e.assert_rebuild_matches();
}
