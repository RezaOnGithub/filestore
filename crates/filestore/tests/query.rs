//! Read-side views: search and the Blob list.

mod common;

use common::{dir, env};
use filestore::query;
use filestore::scan::Operation;
use filestore::semantic::{self, NewRevision};

fn blobs(e: &common::Env, filter: &str, q: Option<&str>) -> Vec<(Vec<String>, i64)> {
    query::blobs(&e.cat, filter, q, 100).unwrap().into_iter().map(|b| (b.paths, b.lineages)).collect()
}

fn search(e: &common::Env, q: &str) -> Vec<String> {
    query::search(&e.cat, q, 100).unwrap().into_iter().map(|v| v.path).collect()
}

#[test]
fn search_folds_ascii_letters_only() {
    let e = env();
    e.write("Äpfel.TXT", b"a");
    e.write("birnen.txt", b"b");
    e.scan(Operation::Inventory, vec![dir("", None)]);
    // SQLite's lower() leaves `Ä` alone, so the query must too.
    assert_eq!(search(&e, "Äpfel"), ["Äpfel.TXT"]);
    assert_eq!(search(&e, "PFEL.t"), ["Äpfel.TXT"]);
    assert!(search(&e, "äpfel").is_empty());
    assert_eq!(search(&e, ".TXT"), ["birnen.txt", "Äpfel.TXT"]);
}

#[test]
fn blob_search_takes_percent_and_underscore_literally() {
    let e = env();
    for (name, data) in [("a_b.txt", "1"), ("axb.txt", "2"), ("a%b.txt", "3"), ("aZZb.txt", "4")] {
        e.write(name, data.as_bytes());
    }
    e.scan(Operation::Verify, vec![dir("", None)]);
    let paths = |q| blobs(&e, "", Some(q)).into_iter().flat_map(|b| b.0).collect::<Vec<_>>();
    assert_eq!(paths("a_b"), ["a_b.txt"]);
    assert_eq!(paths("a%b"), ["a%25b.txt"]);
    assert_eq!(paths("AZZB"), ["aZZb.txt"]);
    assert_eq!(paths("b.txt").len(), 4);
}

#[test]
fn blob_lineage_counts_ignore_removed_lineages_and_revisions() {
    let e = env();
    e.write("a.txt", b"a");
    e.scan(Operation::Verify, vec![dir("", None)]);
    let blob = e.state("a.txt").unwrap().blob.unwrap();
    let rev = |label: &str| NewRevision { blob: blob.clone(), label: Some(label.into()), parents: vec![] };
    let kept = semantic::create_lineage(&e.cat.conn, "kept", &[rev("v1")], None).unwrap();
    let removed = semantic::create_lineage(&e.cat.conn, "removed", &[rev("v1")], None).unwrap();
    assert_eq!(blobs(&e, "lineage", None), [(vec!["a.txt".to_string()], 2)]);

    semantic::tombstone_lineage(&e.cat.conn, &removed).unwrap();
    assert_eq!(blobs(&e, "", None), [(vec!["a.txt".to_string()], 1)]);

    let only = semantic::lineage_detail(&e.cat.conn, &kept).unwrap().revisions[0].id.clone();
    semantic::tombstone_revision(&e.cat.conn, &only).unwrap();
    assert_eq!(blobs(&e, "", None), [(vec!["a.txt".to_string()], 0)]);
    assert!(blobs(&e, "lineage", None).is_empty());
    let entry = query::dir_view(&e.cat, "", false).unwrap().entries.remove(0);
    assert_eq!(entry.lineages, 0);
}

#[test]
fn a_path_filter_matches_paths_as_they_are_shown() {
    let e = env();
    e.write("many/m0001.json", b"{\"n\": 1}");
    e.write("x/100%.json", b"{\"n\": 2}");
    let raw = e.root.join(std::ffi::OsStr::new(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"x/\xff.json")));
    std::fs::write(raw, b"{\"n\": 3}").unwrap();
    e.scan(Operation::Verify, vec![dir("", None)]);
    // The root's `/` before a path, as the UI shows it.
    assert_eq!(search(&e, "/many/m0001.json"), ["many/m0001.json"]);
    assert_eq!(search(&e, "/m0001"), ["many/m0001.json"]);
    assert!(search(&e, "/0001").is_empty(), "no name starts with 0001");
    // A byte that is not UTF-8 as its `%XX`, and `%` as `%25` or as typed.
    assert_eq!(search(&e, "%FF"), ["x/%FF.json"]);
    assert_eq!(search(&e, "/x/%ff.json"), ["x/%FF.json"], "hex digits of either case, as `%XX` is read");
    assert_eq!(search(&e, "100%25"), ["x/100%25.json"]);
    assert_eq!(search(&e, "100%"), ["x/100%25.json"]);
    let paths = |q| blobs(&e, "", Some(q)).into_iter().flat_map(|b| b.0).collect::<Vec<_>>();
    assert_eq!(paths("%FF"), ["x/%FF.json"]);
    assert_eq!(paths("/many/"), ["many/m0001.json"]);
}
