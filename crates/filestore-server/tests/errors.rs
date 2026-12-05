//! Every non-2xx response under `/api` is `{"error": "<message>"}` with
//! `content-type: application/json`, with the status doc/API.md documents.

mod common;

use common::{Server, scratch};
use serde_json::json;
use ureq::http::StatusCode;

#[test]
fn unparseable_input_is_a_json_error() {
    let s = scratch();
    let srv = Server::start(&s);
    let post = |body: &str| srv.authed("POST", "/api/scans").header("content-type", "application/json").body(body).send();

    // Malformed JSON, wrong types, missing fields, unknown enum values.
    for body in [
        "{",
        "",
        "[]",
        r#"{"operation": "inventory", "targets": "docs"}"#,
        r#"{"operation": "inventory", "targets": [{"path": "docs"}]}"#,
        r#"{"operation": "inventory", "targets": [{"path": "docs", "kind": "folder"}]}"#,
        r#"{"operation": "scrub", "targets": []}"#,
        r#"{"operation": "inventory", "targets": [{"path": "docs", "kind": "dir", "depth": -1}]}"#,
    ] {
        let msg = post(body).assert_error(StatusCode::BAD_REQUEST);
        assert!(!msg.contains('\n'), "{msg}");
    }
    let msg = post(r#"{"operation": "inventory", "targets": [{"path": ""}]}"#).assert_error(StatusCode::BAD_REQUEST);
    assert!(msg.contains("missing field `kind`"), "{msg}");

    // A missing or wrong content type.
    let body = r#"{"operation": "inventory", "targets": []}"#;
    srv.authed("POST", "/api/scans").body(body).send().assert_error(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let r = srv.authed("POST", "/api/scans").header("content-type", "text/plain").body(body).send();
    r.assert_error(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    // An optional body, when present, must still be JSON.
    let r = srv.authed("POST", "/api/suggestions/x/accept").header("content-type", "text/plain").body("{}").send();
    r.assert_error(StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // Bad query strings.
    srv.authed("GET", "/api/search").send().assert_error(StatusCode::BAD_REQUEST);
    srv.authed("GET", "/api/dir?history=maybe").send().assert_error(StatusCode::BAD_REQUEST);

    // Bad path parameters.
    srv.authed("GET", "/api/scans/abc").send().assert_error(StatusCode::BAD_REQUEST);
    srv.authed("POST", "/api/scans/99999999999999999999/cancel").send().assert_error(StatusCode::BAD_REQUEST);
}

#[test]
fn unknown_routes_and_wrong_methods_are_json_errors() {
    let s = scratch();
    let srv = Server::start(&s);
    for path in ["/api", "/api/", "/api/nope", "/api/status/", "/api//status", "/api/blobs/x/y"] {
        let msg = srv.authed("GET", path).send().assert_error(StatusCode::NOT_FOUND);
        assert!(msg.contains(path), "{msg}");
    }
    for (method, path, allow) in [
        ("DELETE", "/api/status", "GET,HEAD"),
        ("PUT", "/api/scans", "GET,HEAD,POST"),
        ("OPTIONS", "/api/settings", "GET,HEAD,PUT"),
        ("GET", "/api/root/adopt", "POST"),
    ] {
        let r = srv.authed(method, path).send();
        r.assert_error(StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(r.header("allow"), Some(allow), "{method} {path}");
    }
}

#[test]
fn handler_errors_keep_their_status() {
    let s = scratch();
    let srv = Server::start(&s);
    srv.authed("GET", "/api/blobs/blob_aaaaaaaaaaaaaaaaaaaaaaaaaa").send().assert_error(StatusCode::NOT_FOUND);
    srv.authed("GET", "/api/scans/12345").send().assert_error(StatusCode::NOT_FOUND);
    // `%ZZ` is not a valid path in the text form.
    srv.authed("GET", "/api/dir?path=%25ZZ").send().assert_error(StatusCode::BAD_REQUEST);
    let bad_target = json!({"operation": "inventory", "targets": [{"path": "../x", "kind": "dir"}]});
    srv.authed("POST", "/api/scans").json(&bad_target).send().assert_error(StatusCode::BAD_REQUEST);
    srv.authed("PUT", "/api/settings").json(&json!({"verify_horizon_days": 0})).send().assert_error(StatusCode::BAD_REQUEST);

    // A request ID: an identical retry returns the stored result, reuse
    // with another payload is a conflict.
    let first = json!({"operation": "inventory", "targets": [{"path": "", "kind": "dir"}], "request_id": "r-1"});
    let a = srv.authed("POST", "/api/scans").json(&first).send();
    assert_eq!(a.status, StatusCode::OK, "{}", a.body);
    let b = srv.authed("POST", "/api/scans").json(&first).send();
    assert_eq!(b.status, StatusCode::OK, "{}", b.body);
    assert_eq!(a.json(), b.json());
    let other = json!({"operation": "verify", "targets": [{"path": "", "kind": "dir"}], "request_id": "r-1"});
    srv.authed("POST", "/api/scans").json(&other).send().assert_error(StatusCode::CONFLICT);
    let status = srv.wait_idle();
    assert_eq!(status["last_scan"]["scan_id"], a.json()["id"]);
}
