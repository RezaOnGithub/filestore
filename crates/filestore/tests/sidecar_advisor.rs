//! The sidecar advisor (`sidecar-links`): a manifest of one record held by
//! a verified file, linked as a whole to the one verified file beside it
//! whose name its name extends. IMPLEMENTATION.md 1.11 gives the rules.

mod common;

use common::*;
use filestore::advise::{self, Action, ProposedStatement, Suggestion, priority};
use filestore::links::{self, Submission};
use filestore::scan::Operation;
use filestore::{Error, manifest, query, semantic};
use serde_json::{Value, json};

const RECORD: &[u8] = br#"{"title": "Crab", "formats": [{"id": "hd"}]}"#;

fn proposals(e: &Env) -> Vec<Suggestion> {
    advise::suggestions(&e.cat).unwrap().into_iter().filter(|s| s.advisor == "sidecar-links").collect()
}

fn statements(s: &Suggestion) -> &[ProposedStatement] {
    let Action::LinkStatements { statements } = &s.action else { panic!("{:?}", s.action) };
    statements
}

/// Each proposal's statements as `(base, sidecar, path)`.
fn proposed(e: &Env) -> Vec<(String, String, String)> {
    proposals(e).iter().flat_map(|s| statements(s).iter().map(|p| (p.base.clone(), p.sidecar.clone(), p.path.clone()))).collect()
}

fn triple(base: &str, sidecar: &str, path: &str) -> (String, String, String) {
    (base.into(), sidecar.into(), path.into())
}

/// Write `files` under `dir`, then Verify the directory, rendering each of
/// `sidecars` with `json`.
fn verify_with_sidecars(e: &Env, dir_path: &str, files: &[(&str, &[u8])], sidecars: &[&str]) {
    for (name, bytes) in files {
        e.write(&format!("{dir_path}/{name}"), bytes);
    }
    let mut targets = vec![dir(dir_path, None)];
    targets.extend(sidecars.iter().map(|s| file_as(&format!("{dir_path}/{s}"), vec![builtin("json")])));
    e.verify(targets);
}

fn manifest_at(e: &Env, path: &str) -> String {
    manifest::list(&e.cat.conn, None, Some(path)).unwrap()[0].id.clone()
}

#[test]
fn each_name_pattern_describes_the_file_beside_it() {
    let e = env();
    verify_with_sidecars(&e, "a", &[("x.mp4", b"video a"), ("x.json", RECORD)], &["x.json"]);
    verify_with_sidecars(&e, "b", &[("x.mp4", b"video b"), ("x.info.json", RECORD)], &["x.info.json"]);
    verify_with_sidecars(&e, "c", &[("x.mp4", b"video c"), ("x.mp4.json", RECORD)], &["x.mp4.json"]);
    // A file without an extension, and a name with dots in its stem.
    verify_with_sidecars(&e, "d", &[("notes", b"notes"), ("notes.json", b"{\"n\": 1}"), ("a.b.mkv", b"mkv"), ("a.b.c.json", b"[1]")], &["notes.json", "a.b.c.json"]);
    assert_eq!(
        proposed(&e),
        [
            triple("a", "x.json", "x.mp4"),
            triple("b", "x.info.json", "x.mp4"),
            triple("c", "x.mp4.json", "x.mp4"),
            triple("d", "a.b.c.json", "a.b.mkv"),
            triple("d", "notes.json", "notes"),
        ]
    );
    // One suggestion per directory, with the manifest, the file's Blob,
    // and an evidence item per pair.
    let all = proposals(&e);
    assert_eq!(all.len(), 4);
    let p = &statements(&all[0])[0];
    assert_eq!((p.manifest.as_str(), p.blob.clone()), (manifest_at(&e, "a/x.json").as_str(), e.state("a/x.mp4").unwrap().blob.unwrap()));
    assert_eq!(all[3].evidence.len(), 2);
    assert_eq!(all[3].evidence[0].path, "d/a.b.mkv");
    assert!(all[3].evidence[0].detail.contains("described by a.b.c.json"), "{}", all[3].evidence[0].detail);
    assert!(all[3].title.starts_with("Link 2 sidecars in /d"), "{}", all[3].title);
}

#[test]
fn near_misses_are_not_described() {
    let e = env();
    verify_with_sidecars(
        &e,
        "v",
        &[("x.json", RECORD), ("xy.mp4", b"xy"), ("X.mp4", b"upper"), ("y.json", b"{}"), ("y.json.mp4", b"y")],
        &["x.json", "y.json"],
    );
    assert!(proposed(&e).is_empty(), "{:?}", proposed(&e));
}

#[test]
fn only_an_unambiguous_answer_is_proposed() {
    let e = env();
    // Two files that x.json would describe.
    verify_with_sidecars(&e, "two", &[("x.json", RECORD), ("x.mp4", b"mp4"), ("x.mkv", b"mkv")], &["x.json"]);
    // x.info.json would describe x.mp4, and x.json, which is no manifest.
    verify_with_sidecars(&e, "plain", &[("x.info.json", RECORD), ("x.mp4", b"mp4 2"), ("x.json", b"{\"not\": \"rendered\"}")], &["x.info.json"]);
    assert!(proposed(&e).is_empty(), "{:?}", proposed(&e));
    // Once x.json is a manifest too, it is not the described file: both
    // sidecars of the stem describe x.mp4.
    e.verify(vec![file_as("plain/x.json", vec![builtin("json")])]);
    assert_eq!(proposed(&e), [triple("plain", "x.info.json", "x.mp4"), triple("plain", "x.json", "x.mp4")]);
}

#[test]
fn a_manifest_of_more_or_fewer_than_one_record_is_not_proposed() {
    let e = env();
    e.write("v/x.mp4", b"video");
    e.write("v/x.jsonl", b"{\"a\": 1}\n{\"a\": 2}\n");
    e.write("w/y.mp4", b"video y");
    e.write("w/y.jsonl", b"");
    e.write("z/z.mp4", b"video z");
    e.write("z/z.jsonl", b"{\"a\": 3}\n");
    e.verify(vec![
        dir("", None),
        file_as("v/x.jsonl", vec![builtin("jsonl")]),
        file_as("w/y.jsonl", vec![builtin("jsonl")]),
        file_as("z/z.jsonl", vec![builtin("jsonl")]),
    ]);
    assert_eq!(manifest::list(&e.cat.conn, None, None).unwrap().len(), 3);
    assert_eq!(proposed(&e), [triple("z", "z.jsonl", "z.mp4")]);
}

#[test]
fn only_verified_files_are_paired() {
    let e = env();
    verify_with_sidecars(&e, "v", &[("x.mp4", b"video"), ("x.json", RECORD)], &["x.json"]);
    assert_eq!(proposed(&e).len(), 1);
    // The described file may have changed: nothing is proposed.
    std::thread::sleep(std::time::Duration::from_millis(10));
    e.write("v/x.mp4", b"video, edited");
    e.scan(Operation::Inventory, vec![dir("v", None)]);
    assert!(proposed(&e).is_empty());
    e.verify(vec![file("v/x.mp4")]);
    assert_eq!(proposed(&e).len(), 1);
    // A described file that is only listed: nothing.
    e.write("w/y.mp4", b"video y");
    e.write("w/y.json", RECORD);
    e.scan(Operation::Inventory, vec![dir("w", None)]);
    e.verify(vec![file_as("w/y.json", vec![builtin("json")])]);
    assert_eq!(proposed(&e), [triple("v", "x.json", "x.mp4")]);
    // So is a sidecar that is no longer verified.
    std::thread::sleep(std::time::Duration::from_millis(10));
    e.write("v/x.json", b"{\"title\": \"Edited\"}");
    e.scan(Operation::Inventory, vec![dir("v", None)]);
    assert!(proposed(&e).is_empty());
}

fn submitter() -> Value {
    json!({"name": "test", "version": "1", "configuration": "default"})
}

fn submit(e: &Env, lines: &[Value]) -> String {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    match links::submit(&e.cat.conn, &text).unwrap() {
        Submission::Accepted(a) => a.id,
        Submission::Rejected(r) => panic!("{}", r.message()),
    }
}

#[test]
fn a_file_already_linked_to_the_manifest_is_not_proposed() {
    let e = env();
    verify_with_sidecars(&e, "v", &[("x.mp4", b"video"), ("x.json", RECORD)], &["x.json"]);
    let m = manifest_at(&e, "v/x.json");
    // A statement about another manifest does not count.
    verify_with_sidecars(&e, "other", &[("list.json", b"{\"files\": [\"x.mp4\"]}")], &["list.json"]);
    let other = manifest_at(&e, "other/list.json");
    submit(&e, &[json!({"filestore_links": 1, "manifest": other, "submitter": submitter()}), json!({"path": "v/x.mp4"})]);
    assert_eq!(proposed(&e).len(), 1);
    // A statement about this manifest that links the file's Blob, to an
    // entry, does.
    let stmt = submit(&e, &[json!({"filestore_links": 1, "manifest": m, "submitter": submitter(), "base": "v"}), json!({"path": "x.mp4", "entry": "$.formats[0]"})]);
    assert!(proposed(&e).is_empty());
    // Withdrawn, it no longer counts.
    links::withdraw(&e.cat.conn, &stmt).unwrap();
    assert_eq!(proposed(&e), [triple("v", "x.json", "x.mp4")]);
}

#[test]
fn accepting_links_each_pair_with_its_provenance_and_converges() {
    let e = env();
    verify_with_sidecars(
        &e,
        "v",
        &[("a.mp4", b"video a"), ("a.info.json", RECORD), ("b.mp4", b"video b"), ("b.json", b"{\"title\": \"B\"}")],
        &["a.info.json", "b.json"],
    );
    let s = proposals(&e).pop().unwrap();
    assert_eq!(statements(&s).len(), 2);
    let ops = e.count("SELECT count(*) FROM semantic_ops");
    let accepted = advise::accept_links(&e.cat, &s.id).unwrap();
    assert_eq!(accepted.len(), 2);
    assert_eq!(e.count("SELECT count(*) FROM semantic_ops"), ops + 2);
    assert_eq!(e.count("SELECT count(*) FROM action_provenance"), 1);
    for (a, (sidecar, file)) in accepted.iter().zip([("v/a.info.json", "v/a.mp4"), ("v/b.json", "v/b.mp4")]) {
        assert!(!a.bundle);
        assert_eq!(a.links, 1);
        let d = links::detail(&e.cat.conn, &a.id).unwrap();
        assert_eq!(d.statement.manifest.as_deref(), Some(manifest_at(&e, sidecar).as_str()));
        assert_eq!(d.statement.base.as_deref(), Some("v"));
        assert_eq!((d.statement.submitter.name.as_str(), d.statement.submitter.version.as_str()), ("sidecar-links", "1"));
        let line = &d.lines[0];
        assert_eq!((line.record, line.entry.as_deref(), line.path.as_deref(), line.value.is_none()), (None, None, None, true), "the manifest as a whole");
        assert_eq!(line.blob, e.state(file).unwrap().blob.unwrap());
        // The file's view shows the link.
        let at = query::location_detail(&e.cat, file).unwrap();
        assert_eq!(at.links[0].link.statement, a.id);
    }
    // Every operation names the advisor whose suggestion it accepted.
    let history = semantic::history(&e.cat.conn, 2).unwrap();
    assert!(history.iter().all(|o| o.kind == "submit_link_statement" && o.advisor.as_deref() == Some("sidecar-links")));
    let proposal: String = e.cat.conn.query_row("SELECT proposal FROM action_provenance", [], |r| r.get(0)).unwrap();
    assert!(proposal.contains("\"type\":\"link_statements\""), "{proposal}");
    // It converges: the pairs are linked and not proposed again, and the
    // same suggestion is no longer offered.
    assert!(proposed(&e).is_empty());
    assert!(matches!(advise::accept_links(&e.cat, &s.id), Err(Error::Conflict(_))));
    // Withdrawing a statement makes its pair eligible again.
    links::withdraw(&e.cat.conn, &accepted[1].id).unwrap();
    assert_eq!(proposed(&e), [triple("v", "b.json", "b.mp4")]);
    e.assert_rebuild_matches();
}

#[test]
fn a_stale_acceptance_records_nothing() {
    let e = env();
    verify_with_sidecars(&e, "v", &[("a.mp4", b"video a"), ("a.json", RECORD), ("b.mp4", b"video b"), ("b.json", b"[]")], &["a.json", "b.json"]);
    let s = proposals(&e).pop().unwrap();
    let before = (
        e.count("SELECT count(*) FROM link_statements"),
        e.count("SELECT count(*) FROM semantic_ops"),
        e.count("SELECT count(*) FROM action_provenance"),
    );
    // b.mp4 changes: the suggestion is no longer offered.
    std::thread::sleep(std::time::Duration::from_millis(10));
    e.write("v/b.mp4", b"video b, edited");
    e.scan(Operation::Inventory, vec![dir("v", None)]);
    let err = advise::accept_links(&e.cat, &s.id).unwrap_err();
    assert!(matches!(&err, Error::Conflict(m) if m.contains("no longer offered")), "{err}");
    // Submitted as it was, its line for b.mp4 no longer resolves: nothing
    // is recorded, a.mp4's statement and the provenance included, and the
    // conflict gives the reason.
    let err = advise::link(&e.cat.conn, &s).unwrap_err();
    let Error::Conflict(m) = &err else { panic!("{err}") };
    assert!(m.contains("stale") && m.contains("/v/b.mp4") && m.contains("modified_since_verification"), "{m}");
    assert!(!m.contains("/v/a.mp4"), "{m}");
    let after = (
        e.count("SELECT count(*) FROM link_statements"),
        e.count("SELECT count(*) FROM semantic_ops"),
        e.count("SELECT count(*) FROM action_provenance"),
    );
    assert_eq!(after, before);
    // The suggestion as it is now proposes a.mp4 alone.
    assert_eq!(proposed(&e), [triple("v", "a.json", "a.mp4")]);
}

#[test]
fn proposing_sidecar_links_writes_nothing() {
    let e = env();
    verify_with_sidecars(&e, "v", &[("x.mp4", b"video"), ("x.json", RECORD)], &["x.json"]);
    assert_eq!(proposed(&e).len(), 1);
    let changes = e.cat.conn.total_changes();
    advise::suggestions(&e.cat).unwrap();
    assert_eq!(e.cat.conn.total_changes(), changes);
}

#[test]
fn sidecar_links_rank_with_the_organising_suggestions() {
    let e = env();
    verify_with_sidecars(&e, "v", &[("x.mp4", b"video"), ("x.json", RECORD)], &["x.json"]);
    e.write("v/new.txt", b"never read");
    e.scan(Operation::Inventory, vec![dir("v", None)]);
    let all = advise::suggestions(&e.cat).unwrap();
    let rank = |advisor: &str| all.iter().position(|s| s.advisor == advisor).unwrap_or_else(|| panic!("{advisor}: {all:?}"));
    assert!(rank("unidentified-files") < rank("sidecar-links"));
    assert_eq!(all[rank("sidecar-links")].priority, priority::SIDECAR_LINKS);
    assert_eq!(priority::SIDECAR_LINKS, priority::NAME_SEQUENCE);
    assert!(priority::CONTENT_IN_DOUBT.iter().all(|p| *p < priority::SIDECAR_LINKS));
    const { assert!(priority::BUNDLE_CHECKS < priority::SIDECAR_LINKS) };
}

#[test]
fn evidence_is_capped_and_counted() {
    let e = env();
    let n = 201;
    let mut targets = vec![dir("many", None)];
    for i in 0..n {
        e.write(&format!("many/v{i:03}.mp4"), format!("video {i}").as_bytes());
        e.write(&format!("many/v{i:03}.json"), format!("{{\"n\": {i}}}").as_bytes());
        targets.push(file_as(&format!("many/v{i:03}.json"), vec![builtin("json")]));
    }
    e.verify(targets);
    let s = proposals(&e);
    assert_eq!(s.len(), 1);
    assert_eq!((statements(&s[0]).len(), s[0].evidence.len(), s[0].evidence_total), (n, 200, n));
    let accepted = advise::accept_links(&e.cat, &s[0].id).unwrap();
    assert_eq!(accepted.len(), n);
    assert!(proposed(&e).is_empty());
}

#[test]
fn ambiguity_counts_every_current_file_whatever_its_evidence() {
    let e = env();
    verify_with_sidecars(&e, "z", &[("z.mp4", b"video z"), ("z.json", RECORD)], &["z.json"]);
    assert_eq!(proposed(&e), [triple("z", "z.json", "z.mp4")]);
    // z.mkv appears and is only listed: z.json describes two files now, so
    // nothing is proposed, before as after z.mkv is verified.
    e.write("z/z.mkv", b"another video");
    e.scan(Operation::Inventory, vec![dir("z", None)]);
    assert_eq!(e.state("z/z.mkv").unwrap().content, "unidentified");
    assert!(proposed(&e).is_empty(), "{:?}", proposed(&e));
    e.verify(vec![file("z/z.mkv")]);
    assert!(proposed(&e).is_empty(), "{:?}", proposed(&e));
    // A file whose content was a manifest, now possibly modified, may be
    // anything: it counts too.
    verify_with_sidecars(&e, "w", &[("w.mp4", b"video w"), ("w.info.json", RECORD), ("w.json", b"{\"n\": 1}")], &["w.info.json", "w.json"]);
    assert_eq!(proposed(&e).iter().filter(|p| p.0 == "w").count(), 2, "{:?}", proposed(&e));
    std::thread::sleep(std::time::Duration::from_millis(10));
    e.write("w/w.json", b"{\"n\": 2}");
    e.scan(Operation::Inventory, vec![dir("w", None)]);
    assert!(proposed(&e).iter().all(|p| p.0 != "w"), "w.info.json describes w.mp4 and w.json: {:?}", proposed(&e));
}

#[test]
fn a_file_whose_metadata_could_not_be_read_since_is_not_proposed() {
    let e = env();
    verify_with_sidecars(&e, "v", &[("x.mp4", b"video"), ("x.json", RECORD)], &["x.json"]);
    assert_eq!(proposed(&e).len(), 1);
    // An incomplete listing of `v` names `x.mp4`, but its metadata cannot
    // be read: a scan's evidence written and published by hand, as the
    // scanner records an entry whose `statx` failed (a race, or a
    // filesystem error). The file stays verified by status, with nothing
    // failed in its reads, and a path line naming it no longer resolves
    // (`evidence_unresolved`): the advisor's resolution check is what
    // leaves it out.
    let c = &e.cat.conn;
    let (dir_loc, entry_loc, epoch, ino): (i64, i64, i64, i64) = c
        .query_row(
            "SELECT d.location_id, l.id, d.epoch_id, d.ino FROM occurrences d JOIN locations l ON l.parent_id = d.location_id
             WHERE l.path = CAST('v/x.mp4' AS BLOB) AND d.ended_seq IS NULL",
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
         VALUES (?1, 'incomplete', 'stable', 1, 'confirmed', 0, 3)",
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
    let st = e.state("v/x.mp4").unwrap();
    assert!(st.content == "verified" && !st.modified && st.issue.is_none(), "{st:?}");
    assert!(proposed(&e).is_empty(), "a line naming x.mp4 would not resolve: {:?}", proposed(&e));
}

#[test]
fn at_most_a_hundred_directories_are_proposed() {
    let e = env();
    let mut targets = vec![dir("", None)];
    for i in 0..101 {
        e.write(&format!("d{i:03}/v.mp4"), format!("video {i}").as_bytes());
        e.write(&format!("d{i:03}/v.json"), format!("{{\"n\": {i}}}").as_bytes());
        targets.push(file_as(&format!("d{i:03}/v.json"), vec![builtin("json")]));
    }
    e.verify(targets);
    let s = proposals(&e);
    assert_eq!(s.len(), 100, "one suggestion per directory, at most 100");
    assert_eq!(statements(&s[0])[0].base, "d000");
    assert_eq!(statements(&s[99])[0].base, "d099");
}

#[test]
fn the_advisor_looks_names_up_instead_of_comparing_every_file() {
    let e = env();
    let n = 1000;
    let mut targets = vec![dir("big", None)];
    for i in 0..n {
        e.write(&format!("big/v{i:04}.mp4"), format!("video {i}").as_bytes());
        e.write(&format!("big/v{i:04}.json"), format!("{{\"n\": {i}}}").as_bytes());
        targets.push(file_as(&format!("big/v{i:04}.json"), vec![builtin("json")]));
    }
    e.verify(targets);
    let before = advise::sidecar_names_examined();
    let s = proposals(&e);
    let examined = advise::sidecar_names_examined() - before;
    assert_eq!(statements(&s[0]).len(), n);
    // Two lookups per sidecar (its stem has no dot), where comparing every
    // file of the directory with each sidecar examines 2 * n names each.
    assert!(examined <= 2 * n, "{examined} names examined for {n} sidecars");
}
