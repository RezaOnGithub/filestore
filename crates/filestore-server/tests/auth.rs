//! The access token: required on every `/api` request as a bearer header,
//! never taken from a cookie, kept private in `<catalog>/token`.

mod common;

use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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
        ("GET", "/api/files?path=docs"),
        // Requests without a body, which a page on another origin could
        // send if the browser added a credential by itself.
        ("POST", "/api/root/adopt"),
        ("POST", "/api/scans/1/cancel"),
        ("POST", "/api/suggestions/sug_0/accept"),
        ("DELETE", "/api/blobs/blob_0/thumbnail-override"),
        ("GET", "/api/no-such-route"),
        ("GET", "/api"),
    ] {
        let r = srv.request(method, path).send();
        r.assert_error(StatusCode::UNAUTHORIZED);
        assert_eq!(r.header("www-authenticate"), Some("Bearer"));
    }
    let r = srv.request("POST", "/api/scans").json(&json!({"operation": "inventory", "targets": []})).send();
    r.assert_error(StatusCode::UNAUTHORIZED);

    // Wrong credentials of every kind; a cookie never authenticates, even
    // one holding the valid token.
    let wrong = format!("{}0", &srv.token[1..]);
    for (name, value) in [
        ("authorization", format!("Bearer {wrong}")),
        ("authorization", format!("Basic {}", srv.token)),
        ("authorization", srv.token.clone()),
        ("cookie", format!("filestore_token_{}={}", srv.port, srv.token)),
        ("cookie", format!("token={}", srv.token)),
    ] {
        srv.request("GET", "/api/status").header(name, &value).send().assert_error(StatusCode::UNAUTHORIZED);
    }

    // A page reached through DNS rebinding has no bearer header.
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
fn the_old_token_url_sets_no_cookie() {
    let s = scratch();
    let srv = Server::start(&s);
    // Just the UI (404 when it is not built), with no cookie.
    let r = srv.request("GET", &format!("/?token={}", srv.token)).send();
    assert!(matches!(r.status, StatusCode::OK | StatusCode::NOT_FOUND), "{r:?}");
    assert_eq!(r.header("set-cookie"), None);
    assert!(!r.body.contains(srv.token.as_str()));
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

/// Run `serve` on an existing catalog, expecting it to refuse to start;
/// returns its error output. A server that starts instead is killed after
/// 10 s and fails the test, rather than leaving it hanging.
fn refused(s: &common::Scratch) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_filestore"))
        .args(["serve", "--listen", "127.0.0.1:0", "--catalog"])
        .arg(&s.catalog)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("serve did not refuse to start within 10 s");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
    assert!(!status.success(), "{err}");
    err
}

#[test]
fn a_damaged_token_file_is_refused() {
    let s = scratch();
    Server::start(&s).stop();
    fs::write(s.catalog.join("token"), "").unwrap();
    let err = refused(&s);
    assert!(err.contains("does not hold a valid token; delete it"), "{err}");
}

#[test]
fn an_unsafe_token_file_is_refused_not_repaired() {
    let s = scratch();
    let first = Server::start(&s);
    let token = first.token.clone();
    first.stop();
    let path = s.catalog.join("token");
    let set_mode = |mode| fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();

    // Readable or writable by group or others: refused, and left as it is.
    for mode in [0o640, 0o620, 0o604, 0o602, 0o644] {
        set_mode(mode);
        let err = refused(&s);
        assert!(err.contains(&format!("accessible to other users (mode {mode:03o})")), "{err}");
        assert!(err.contains("delete it"), "{err}");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, mode);
    }
    set_mode(0o600);

    // A symlink, even to a private file holding the token.
    let elsewhere = s.catalog.with_file_name("token-elsewhere");
    fs::rename(&path, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
    let err = refused(&s);
    assert!(err.contains("is a symbolic link; delete it"), "{err}");
    fs::remove_file(&path).unwrap();

    // Not a regular file: a directory, or a FIFO, which must not hang.
    fs::create_dir(&path).unwrap();
    let err = refused(&s);
    assert!(err.contains("is not a regular file; delete it"), "{err}");
    fs::remove_dir(&path).unwrap();
    assert!(Command::new("mkfifo").arg(&path).status().unwrap().success());
    let err = refused(&s);
    assert!(err.contains("is not a regular file; delete it"), "{err}");
    fs::remove_file(&path).unwrap();

    // Restored, the token works again.
    fs::rename(&elsewhere, &path).unwrap();
    assert_eq!(Server::start(&s).token, token);
}

#[test]
fn an_exposed_catalog_directory_is_reported_not_changed() {
    let s = scratch();
    let catalog = s.catalog.to_str().unwrap();
    let out = cli(&["init", "--catalog", catalog, "--root", s.root.to_str().unwrap()]);
    assert_eq!(fs::metadata(&s.catalog).unwrap().permissions().mode() & 0o777, 0o700);
    let quiet = cli(&["rebuild", "--catalog", catalog]);
    for o in [&out, &quiet] {
        assert!(!String::from_utf8_lossy(&o.stderr).contains("warning"), "{o:?}");
    }

    // An existing catalog that others can read still works, with a warning.
    fs::set_permissions(&s.catalog, fs::Permissions::from_mode(0o755)).unwrap();
    for args in [["rebuild", "--catalog", catalog], ["suggest", "--catalog", catalog]] {
        let err = String::from_utf8_lossy(&cli(&args).stderr).into_owned();
        assert!(err.contains("accessible to other users (mode 755)"), "{err}");
        assert!(err.contains(&format!("chmod 700 {}", s.catalog.canonicalize().unwrap().display())), "{err}");
    }
    assert_eq!(fs::metadata(&s.catalog).unwrap().permissions().mode() & 0o777, 0o755);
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
        format!("/api/blobs/{blob}/artifacts/thumbnail-0000000000000000.png"),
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
        assert_eq!(r.header("set-cookie"), None, "{path}");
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
