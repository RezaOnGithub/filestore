//! Read-side views: search and the Blob list.

mod common;

use common::{dir, env};
use filestore::query;
use filestore::scan::Operation;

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
