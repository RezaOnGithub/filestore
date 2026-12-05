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
