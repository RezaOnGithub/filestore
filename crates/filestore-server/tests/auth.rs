//! The access token: required on every `/api` request, given to a browser
//! as a cookie by `/?token=`, kept private in `<catalog>/token`.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use common::{Server, cli, scratch};
use serde_json::json;
use ureq::http::StatusCode;

#[test]
fn api_requests_without_the_token_are_refused() {
    let s = scratch();
    let srv = Server::start(&s);
    for (method, path) in [
        ("GET", "/api/status"),
        ("GET", "/api/tree"),
        ("GET", "/api/scans"),
        ("POST", "/api/root/adopt"),
        ("GET", "/api/no-such-route"),
        ("GET", "/api"),
    ] {
        let r = srv.request(method, path).send();
        r.assert_error(StatusCode::UNAUTHORIZED);
        assert_eq!(r.header("www-authenticate"), Some("Bearer"));
    }
    let r = srv.request("POST", "/api/scans").json(&json!({"operation": "inventory", "targets": []})).send();
    r.assert_error(StatusCode::UNAUTHORIZED);

    // Wrong credentials of every kind.
    let wrong = format!("{}0", &srv.token[1..]);
    let cookie = format!("filestore_token_{}", srv.port);
    for (name, value) in [
        ("authorization", format!("Bearer {wrong}")),
        ("authorization", format!("Basic {}", srv.token)),
        ("authorization", srv.token.clone()),
        ("cookie", format!("{cookie}={wrong}")),
        ("cookie", format!("filestore_token_1={}", srv.token)),
        ("cookie", format!("{cookie}=")),
    ] {
        srv.request("GET", "/api/status").header(name, &value).send().assert_error(StatusCode::UNAUTHORIZED);
    }

    // A page reached through DNS rebinding has neither header nor cookie.
    let r = srv.request("GET", "/api/status").header("host", "evil.example").send();
    r.assert_error(StatusCode::UNAUTHORIZED);

    // The bearer token is accepted, the scheme in any case.
    assert_eq!(srv.authed("GET", "/api/status").send().status, StatusCode::OK);
    let r = srv.request("GET", "/api/status").header("authorization", &format!("bearer {}", srv.token)).send();
    assert_eq!(r.status, StatusCode::OK);

    // Static files need no token (404 when the UI is not built).
    let r = srv.request("GET", "/").send();
    assert!(matches!(r.status, StatusCode::OK | StatusCode::NOT_FOUND), "{r:?}");
}

#[test]
fn token_url_sets_a_cookie_that_authenticates() {
    let s = scratch();
    let srv = Server::start(&s);
    let r = srv.request("GET", &format!("/?token={}", srv.token)).send();
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.header("location"), Some("/"));
    let set = r.header("set-cookie").expect("a cookie");
    let mut parts = set.split("; ");
    let pair = parts.next().unwrap();
    assert_eq!(pair, format!("filestore_token_{}={}", srv.port, srv.token));
    let mut attrs: Vec<&str> = parts.collect();
    attrs.sort();
    assert_eq!(attrs, ["HttpOnly", "Path=/", "SameSite=Strict"]);

    let r = srv.request("GET", "/api/status").header("cookie", &format!("other=1; {pair}")).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // A wrong token gets no cookie.
    for bad in [format!("{}0", &srv.token[1..]), String::new(), "x".into()] {
        let r = srv.request("GET", &format!("/?token={bad}")).send();
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        assert_eq!(r.header("set-cookie"), None);
    }
}

#[test]
fn token_file_is_private_and_reused() {
    let s = scratch();
    let path = s.catalog.join("token");
    let first = Server::start(&s);
    let token = first.token.clone();
    assert_eq!(fs::read_to_string(&path).unwrap(), token);
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(token.len() >= 32 && token.bytes().all(|b| b.is_ascii_hexdigit()), "{token}");
    first.stop();

    let again = Server::start(&s);
    assert_eq!(again.token, token);
    assert_eq!(again.authed("GET", "/api/status").send().status, StatusCode::OK);
    again.stop();

    fs::remove_file(&path).unwrap();
    let renewed = Server::start(&s);
    assert_ne!(renewed.token, token);
    assert_eq!(fs::read_to_string(&path).unwrap(), renewed.token);
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    let r = renewed.request("GET", "/api/status").header("authorization", &format!("Bearer {token}")).send();
    r.assert_error(StatusCode::UNAUTHORIZED);
}

#[test]
fn a_damaged_token_file_is_refused() {
    let s = scratch();
    Server::start(&s).stop();
    fs::write(s.catalog.join("token"), "").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_filestore"))
        .args(["serve", "--listen", "127.0.0.1:0", "--catalog"])
        .arg(&s.catalog)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("does not hold a valid token; delete it"), "{err}");
}

#[test]
fn only_serve_creates_the_token() {
    let s = scratch();
    let catalog = s.catalog.to_str().unwrap();
    cli(&["init", "--catalog", catalog, "--root", s.root.to_str().unwrap()]);
    cli(&["scan", "--catalog", catalog, "inventory"]);
    cli(&["suggest", "--catalog", catalog]);
    cli(&["rebuild", "--catalog", catalog]);
    assert!(!s.catalog.join("token").exists());
    Server::start(&s).stop();
    assert!(s.catalog.join("token").exists());
}

#[test]
fn no_response_contains_the_token() {
    let s = scratch();
    let srv = Server::start(&s);
    let t = &srv.token;
    let r = srv.authed("POST", "/api/scans").json(&json!({"operation": "verify", "targets": [{"path": "", "kind": "dir"}]})).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let scan = r.json()["id"].as_i64().unwrap();
    srv.wait_idle();
    let blob = srv.get_json("/api/blobs")[0]["id"].as_str().unwrap().to_owned();
    let hier = srv.authed("POST", "/api/tag-hierarchies").json(&json!({"name": "topic"})).send().json()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let tag = srv.authed("POST", "/api/tags").json(&json!({"hierarchy": hier, "name": "x"})).send().json()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let lineage = srv.authed("POST", "/api/lineages").json(&json!({"title": "T", "revisions": [{"blob": blob}]})).send().json()
        ["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let paths = [
        "/api/status".to_owned(),
        "/api/tree".into(),
        "/api/dir?path=docs&history=true".into(),
        "/api/location?path=docs/a.txt".into(),
        "/api/search?q=a".into(),
        "/api/blobs".into(),
        format!("/api/blobs/{blob}"),
        "/api/scans".into(),
        format!("/api/scans/{scan}"),
        "/api/suggestions".into(),
        "/api/tags".into(),
        "/api/lineages".into(),
        format!("/api/lineages/{lineage}"),
        "/api/history".into(),
        "/api/settings".into(),
        format!("/api/tags/{tag}"),
        "/api/no-such-route".into(),
    ];
    for path in &paths {
        let r = srv.authed("GET", path).send();
        assert!(!r.body.contains(t.as_str()), "{path}: {}", r.body);
        for (name, value) in &r.headers {
            assert!(!value.to_str().unwrap_or("").contains(t.as_str()), "{path}: header {name}");
        }
        let r = srv.request("GET", path).send();
        assert!(!r.body.contains(t.as_str()), "{path} without a token: {}", r.body);
    }
    // Nor does the UI (when built) carry it.
    let r = srv.request("GET", "/").send();
    assert!(!r.body.contains(t.as_str()));
}
