//! Behaviour of individual routes, as doc/API.md describes it.

mod common;

use common::{Server, scratch};
use serde_json::{Value, json};
use ureq::http::StatusCode;

/// Run a scan and wait for it.
fn scan(srv: &Server, operation: &str, path: &str) {
    let body = json!({"operation": operation, "targets": [{"path": path, "kind": "dir"}]});
    let r = srv.authed("POST", "/api/scans").json(&body).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    srv.wait_idle();
}

fn blob_at(srv: &Server, path: &str) -> String {
    srv.get_json(&format!("/api/location?path={path}"))["current"]["blob"].as_str().unwrap().to_owned()
}

fn post(srv: &Server, path: &str, body: Value) -> Value {
    let r = srv.authed("POST", path).json(&body).send();
    assert_eq!(r.status, StatusCode::OK, "POST {path}: {}", r.body);
    r.json()
}

#[test]
fn a_null_label_clears_a_revision_label() {
    let s = scratch();
    let srv = Server::start(&s);
    scan(&srv, "verify", "docs");
    let blob = blob_at(&srv, "docs/a.txt");
    let lineage = post(&srv, "/api/lineages", json!({"title": "L", "revisions": [{"blob": blob, "label": "v1"}]}));
    let lineage = format!("/api/lineages/{}", lineage["id"].as_str().unwrap());
    let rev = srv.get_json(&lineage)["revisions"][0]["id"].as_str().unwrap().to_owned();
    let label = || srv.get_json(&lineage)["revisions"][0]["label"].clone();
    let patch = |body: Value| srv.authed("PATCH", &format!("/api/revisions/{rev}")).json(&body).send();

    assert_eq!(patch(json!({})).status, StatusCode::OK);
    assert_eq!(label(), "v1", "an absent label is unchanged");
    assert_eq!(patch(json!({"label": null})).status, StatusCode::OK);
    assert_eq!(label(), Value::Null, "null clears the label");
    assert_eq!(patch(json!({"label": " v2 "})).status, StatusCode::OK);
    assert_eq!(label(), "v2");
    assert_eq!(patch(json!({"label": ""})).status, StatusCode::OK);
    assert_eq!(label(), Value::Null, "an empty label clears it");
    patch(json!({"label": 5})).assert_error(StatusCode::BAD_REQUEST);
}

#[test]
fn suggestions_of_another_type_are_refused_as_provenance() {
    let s = scratch();
    let srv = Server::start(&s);
    scan(&srv, "inventory", "");
    scan(&srv, "verify", "docs");
    // c.txt is still unidentified, so a scan suggestion is on offer.
    let suggestions = srv.get_json("/api/suggestions");
    let scan_suggestion = suggestions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["action"]["type"] == "scan")
        .unwrap_or_else(|| panic!("no scan suggestion: {suggestions}"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (a, b) = (blob_at(&srv, "docs/a.txt"), blob_at(&srv, "docs/b.txt"));

    let r = srv
        .authed("POST", "/api/lineages")
        .json(&json!({"title": "L", "revisions": [{"blob": a}], "suggestion": scan_suggestion}))
        .send();
    r.assert_error(StatusCode::BAD_REQUEST);

    let lineage = post(&srv, "/api/lineages", json!({"title": "L", "revisions": [{"blob": a}]}));
    let id = lineage["id"].as_str().unwrap();
    let r = srv
        .authed("POST", &format!("/api/lineages/{id}/revisions"))
        .json(&json!({"blob": b, "suggestion": scan_suggestion}))
        .send();
    let msg = r.assert_error(StatusCode::BAD_REQUEST);
    assert!(msg.contains("does not add a revision"), "{msg}");
    let view = srv.get_json(&format!("/api/lineages/{id}"));
    assert_eq!(view["revisions"].as_array().unwrap().len(), 1, "{view}");
    assert_eq!(srv.get_json("/api/history")[0]["kind"], "create_lineage");
}

#[test]
fn only_a_verify_names_extractors() {
    let s = scratch();
    let srv = Server::start(&s);
    let extractors = json!([{"name": "thumbnail", "config": {"size": 128}}]);
    for operation in ["check", "inventory"] {
        let body = json!({"operation": operation, "targets": [{"path": "", "kind": "dir"}], "extractors": extractors});
        let msg = srv.authed("POST", "/api/scans").json(&body).send().assert_error(StatusCode::BAD_REQUEST);
        assert!(msg.contains("only a verify request"), "{msg}");
    }
    let body = json!({"operation": "verify", "targets": [{"path": "", "kind": "dir"}], "extractors": [{"name": "nope"}]});
    let msg = srv.authed("POST", "/api/scans").json(&body).send().assert_error(StatusCode::BAD_REQUEST);
    assert!(msg.contains("unknown extractor"), "{msg}");
    assert_eq!(srv.get_json("/api/scans"), json!([]), "nothing was queued");
}

#[test]
fn adopting_a_root_that_came_back_clears_the_pending_change() {
    let s = scratch();
    let srv = Server::start(&s);
    scan(&srv, "inventory", "");
    // Replace the root with a copy: the next scan fails and the change is
    // pending.
    let original = s.root.with_file_name("files.orig");
    std::fs::rename(&s.root, &original).unwrap();
    let cp = std::process::Command::new("cp").arg("-a").arg(&original).arg(&s.root).status().unwrap();
    assert!(cp.success());
    scan(&srv, "inventory", "");
    let status = srv.get_json("/api/status");
    assert_eq!(status["last_scan"]["outcome"], "failed", "{status}");
    assert_eq!(status["info"]["pending_root_change"]["reason"], "root_replaced", "{status}");

    // Put the original back: there is nothing to adopt, and nothing pending.
    std::fs::remove_dir_all(&s.root).unwrap();
    std::fs::rename(&original, &s.root).unwrap();
    srv.authed("POST", "/api/root/adopt").send().assert_error(StatusCode::CONFLICT);
    let status = srv.get_json("/api/status");
    assert_eq!(status["info"]["pending_root_change"], Value::Null, "{status}");
    assert_eq!(status["info"]["epochs"], 1);
    assert_eq!(srv.get_json("/api/history"), json!([]));
}
