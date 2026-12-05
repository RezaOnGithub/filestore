//! Read-side views: search and the Blob list.

mod common;

use common::{dir, env};
use filestore::query;
use filestore::scan::Operation;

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
