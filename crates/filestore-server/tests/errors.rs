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

/// Every route that takes a JSON body, with a body it would accept.
const BODY_ROUTES: [(&str, &str, &str); 12] = [
    ("POST", "/api/scans", r#"{"operation": "inventory", "targets": [{"path": "", "kind": "dir"}]}"#),
    ("POST", "/api/suggestions/sug_0/accept", r#"{"request_id": "r"}"#),
    ("POST", "/api/tag-hierarchies", r#"{"name": "h"}"#),
    ("POST", "/api/tags", r#"{"hierarchy": "hier_0", "name": "t"}"#),
    ("PATCH", "/api/tags/tag_0", r#"{"name": "t"}"#),
    ("POST", "/api/assignments", r#"{"target_kind": "blob", "target": "blob_0", "hierarchy": "hier_0"}"#),
    ("POST", "/api/lineages", r#"{"title": "L"}"#),
    ("PATCH", "/api/lineages/lin_0", r#"{"title": "L"}"#),
    ("POST", "/api/lineages/lin_0/revisions", r#"{"blob": "blob_0"}"#),
    ("PATCH", "/api/revisions/rev_0", r#"{"label": "v"}"#),
    ("PUT", "/api/settings", r#"{"verify_horizon_days": 730}"#),
    ("PUT", "/api/blobs/blob_0/thumbnail-override", r#"{"blob": "blob_1"}"#),
];

#[test]
fn every_body_route_answers_bad_bodies_with_the_error_shape() {
    let s = scratch();
    let srv = Server::start(&s);
    for (method, path, good) in BODY_ROUTES {
        let send = |content_type: Option<&str>, body: &str| {
            let r = srv.authed(method, path);
            match content_type {
                Some(t) => r.header("content-type", t),
                None => r,
            }
            .body(body)
            .send()
        };
        for bad in ["{", "[]", "{\"request_id\": 5, \"name\": 5, \"title\": 5, \"label\": 5}"] {
            let r = send(Some("application/json"), bad);
            assert_eq!(r.status, StatusCode::BAD_REQUEST, "{method} {path} {bad}: {}", r.body);
            r.assert_error(StatusCode::BAD_REQUEST);
        }
        let r = send(Some("text/plain"), good);
        assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{method} {path}: {}", r.body);
        r.assert_error(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        // The body of /accept is optional: without a content type it is
        // ignored, and the unknown suggestion is the error.
        let expected = if path.ends_with("/accept") { StatusCode::CONFLICT } else { StatusCode::UNSUPPORTED_MEDIA_TYPE };
        send(None, good).assert_error(expected);
    }
}

#[test]
fn a_body_over_2_mib_is_refused() {
    const LIMIT: usize = 2 * 1024 * 1024;
    let s = scratch();
    let srv = Server::start(&s);
    // A valid settings body padded to `len` bytes with an ignored field.
    let body = |len: usize| {
        let (head, tail) = (r#"{"verify_horizon_days": 700, "pad": ""#, r#""}"#);
        format!("{head}{}{tail}", "x".repeat(len - head.len() - tail.len()))
    };
    let put = |len| srv.authed("PUT", "/api/settings").header("content-type", "application/json").body(&body(len)).send();
    assert_eq!(put(LIMIT).status, StatusCode::OK);
    // One byte more. The server reads the whole body before it refuses it,
    // so the response never races the client's write.
    let msg = put(LIMIT + 1).assert_error(StatusCode::PAYLOAD_TOO_LARGE);
    assert!(msg.contains("length limit exceeded"), "{msg}");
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
