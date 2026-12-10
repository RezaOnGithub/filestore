//! Link statements and bundle checks through the API, as doc/API.md
//! describes them.

mod common;

use common::{Server, scratch};
use serde_json::{Value, json};
use ureq::http::StatusCode;

fn header(base: &str) -> Value {
    json!({"filestore_links": 1, "submitter": {"name": "api-test", "version": "1", "configuration": "default"}, "base": base, "bundle": true})
}

fn jsonl(lines: &[Value]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

fn scan(srv: &Server, body: Value) -> i64 {
    let r = srv.authed("POST", "/api/scans").json(&body).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    srv.wait_idle();
    r.json()["id"].as_i64().unwrap()
}

fn submit(srv: &Server, path: &str, body: &str) -> common::Resp {
    srv.authed("POST", path).header("content-type", "application/jsonl").body(body).send()
}

/// A rejected statement's 400: the error shape with `failures` and
/// `failures_total` beside `error`, and nothing else. Returns the message
/// and the failures, checking the total when every failure is listed.
fn rejection(r: common::Resp) -> (String, Value) {
    let (msg, failures, total) = rejection_with_total(r);
    assert_eq!(failures.as_array().unwrap().len() as u64, total);
    (msg, failures)
}

fn rejection_with_total(r: common::Resp) -> (String, Value, u64) {
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", &r.body[..r.body.len().min(500)]);
    assert_eq!(r.header("content-type"), Some("application/json"));
    let v = r.json();
    let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
    assert_eq!(keys, vec!["error", "failures", "failures_total"], "{v}");
    (v["error"].as_str().unwrap().to_owned(), v["failures"].clone(), v["failures_total"].as_u64().unwrap())
}

fn declare(srv: &Server) -> Value {
    let r = submit(srv, "/api/link-statements", &jsonl(&[header("docs"), json!({"path": "a.txt", "role": "first"}), json!({"path": "b.txt"})]));
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    r.json()
}

#[test]
fn a_bundle_is_declared_checked_and_withdrawn() {
    let s = scratch();
    let srv = Server::start(&s);
    scan(&srv, json!({"operation": "verify", "targets": [{"path": "", "kind": "dir"}]}));
    let a = declare(&srv);
    let id = a["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("stmt_"), "{a}");
    assert_eq!(a, json!({"id": id, "op": a["op"], "bundle": true, "links": 2, "evaluated_seq": 1, "replaces": null}));

    let list = srv.get_json("/api/link-statements");
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!((list[0]["id"].as_str(), list[0]["status"].as_str(), list[0]["base"].as_str()), (Some(id.as_str()), Some("current"), Some("docs")));
    let detail = srv.get_json(&format!("/api/link-statements/{id}"));
    assert_eq!(detail["lines"][0]["path"], "a.txt");
    assert_eq!(detail["lines"][0]["role"], "first");
    assert_eq!(detail["lines"][0]["verified_in_scan"], 1);
    assert_eq!(detail["checks"], json!([]));

    // Check it at its base.
    let check = scan(&srv, json!({"operation": "check", "targets": [{"path": "docs", "kind": "dir"}], "bundle": id}));
    let s = srv.get_json(&format!("/api/scans/{check}"));
    assert_eq!(s["scan"]["bundle"], id.as_str());
    assert_eq!(s["bundle_check"]["state"], "intact", "{s}");
    assert_eq!(s["bundle_check"]["base"], "docs");
    let c = srv.get_json(&format!("/api/bundle-checks/{check}"));
    assert_eq!((c["statement"].as_str(), c["state"].as_str(), c["scan"].as_i64()), (Some(id.as_str()), Some("intact"), Some(check)));
    assert_eq!(c["report"]["paths"][0], json!({"path": "a.txt", "expected": detail["lines"][0]["blob"], "outcome": "verified_match", "found": null, "kind": null, "reason": null}));
    assert_eq!(c["report"]["counts"]["verified_match"], 2);
    let detail = srv.get_json(&format!("/api/link-statements/{id}"));
    assert_eq!(detail["checks"][0]["state"], "intact");
    assert_eq!(detail["checks"][0]["scan"], check);

    // The Blob's links, and the file's, marked where the bundle occurs.
    let blob = detail["lines"][0]["blob"].as_str().unwrap();
    let b = srv.get_json(&format!("/api/blobs/{blob}"));
    assert_eq!(b["links"][0]["statement"], id.as_str());
    assert_eq!(b["links"][0]["path"], "a.txt");
    let loc = srv.get_json("/api/location?path=docs/a.txt");
    let link = &loc["links"][0];
    assert_eq!((link["applies"].as_bool(), link["bundle_base"].as_str()), (Some(true), Some("docs")), "{loc}");
    assert_eq!(link["check"]["state"], "intact");
    assert_eq!(srv.get_json("/api/location?path=c.txt")["links"], json!([]));

    // Withdraw it.
    let r = srv.authed("POST", &format!("/api/link-statements/{id}/withdraw")).send();
    assert_eq!((r.status, r.json()), (StatusCode::OK, json!({})));
    assert_eq!(srv.get_json("/api/link-statements"), json!([]));
    let all = srv.get_json("/api/link-statements?history=true");
    assert_eq!(all[0]["status"], "withdrawn");
    assert_eq!(srv.get_json(&format!("/api/blobs/{blob}"))["links"], json!([]));
    let kinds: Vec<String> = srv.get_json("/api/history").as_array().unwrap().iter().map(|o| o["kind"].as_str().unwrap().to_owned()).collect();
    assert_eq!(kinds, vec!["withdraw_link_statement", "submit_link_statement"]);
    // A withdrawn bundle cannot be checked.
    let body = json!({"operation": "check", "targets": [{"path": "docs", "kind": "dir"}], "bundle": id});
    srv.authed("POST", "/api/scans").json(&body).send().assert_error(StatusCode::CONFLICT);
}

#[test]
fn a_rejected_statement_is_an_error_and_records_nothing() {
    let s = scratch();
    let srv = Server::start(&s);
    scan(&srv, json!({"operation": "inventory", "targets": [{"path": "", "kind": "dir"}]}));
    scan(&srv, json!({"operation": "verify", "targets": [{"path": "docs", "kind": "dir"}]}));
    let body = jsonl(&[
        header("docs"),
        json!({"path": "a.txt"}),
        json!({"path": "missing; line 9: x.txt"}),
        json!({"path": "b.txt", "size": 6}),
    ]);
    let (msg, failures) = rejection(submit(&srv, "/api/link-statements", &body));
    assert!(msg.starts_with("the statement was rejected and nothing was recorded; 2 lines failed:"), "{msg}");
    assert!(msg.contains("line 4: invalid: unknown members: size"), "{msg}");
    // A path may hold `; ` and `: `: `failures` keeps every line apart.
    assert_eq!(
        failures,
        json!([
            {"line": 3, "reason": "location_unknown", "path": "missing; line 9: x.txt",
             "message": "there is no current occurrence at docs/missing; line 9: x.txt"},
            {"line": 4, "reason": "invalid", "path": "b.txt", "message": "unknown members: size"},
        ])
    );
    // c.txt was never verified; a header failure has no path.
    let mut bad_header = header("");
    bad_header["colour"] = json!("red");
    let body = jsonl(&[bad_header, json!({"path": "c.txt"})]);
    let (msg, failures) = rejection(submit(&srv, "/api/link-statements", &body));
    assert!(msg.contains("line 2: occurrence_unidentified"), "{msg}");
    assert_eq!(failures[0], json!({"line": 1, "reason": "invalid", "path": null, "message": "unknown header members: colour"}));
    assert_eq!((failures[1]["line"].as_i64(), failures[1]["path"].as_str()), (Some(2), Some("c.txt")));
    assert_eq!(srv.get_json("/api/link-statements?history=true"), json!([]));
    assert_eq!(srv.get_json("/api/history"), json!([]));
    // A statement with many failing lines: the message names the first 20,
    // `failures` holds the first 1,000, `failures_total` counts them all.
    let mut many = vec![header("docs")];
    many.extend((0..1200).map(|i| json!({"path": format!("gone/{i}")})));
    let (msg, failures, total) = rejection_with_total(submit(&srv, "/api/link-statements", &jsonl(&many)));
    assert_eq!((failures.as_array().unwrap().len(), total), (1000, 1200));
    assert_eq!((failures[0]["line"].as_u64(), failures[999]["line"].as_u64()), (Some(2), Some(1001)));
    assert!(msg.starts_with("the statement was rejected and nothing was recorded; 1200 lines failed: line 2:"), "{msg}");
    assert!(msg.ends_with("; and 1180 more failures"), "{msg}");

    // The body is JSON Lines, and says so.
    let good = jsonl(&[header("docs"), json!({"path": "a.txt"})]);
    for t in [None, Some("application/json"), Some("text/plain")] {
        let r = srv.authed("POST", "/api/link-statements");
        let r = match t {
            Some(t) => r.header("content-type", t),
            None => r,
        };
        let msg = r.body(&good).send().assert_error(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert!(msg.contains("application/jsonl"), "{msg}");
    }
    // A statement may be larger than other bodies: up to 64 MiB.
    let padded = |len: usize| {
        let (head, line) = (header("docs").to_string(), json!({"path": "a.txt"}).to_string());
        format!("{head}{}\n{line}\n", " ".repeat(len - head.len() - line.len() - 2))
    };
    let r = submit(&srv, "/api/link-statements", &padded(3 * 1024 * 1024));
    assert_eq!(r.status, StatusCode::OK, "3 MiB, over the 2 MiB of other routes: {}", &r.body[..r.body.len().min(300)]);
    let msg = submit(&srv, "/api/link-statements", &padded(64 * 1024 * 1024 + 1)).assert_error(StatusCode::PAYLOAD_TOO_LARGE);
    assert!(msg.contains("length limit exceeded"), "{msg}");
    srv.request("POST", "/api/link-statements").header("content-type", "application/jsonl").body(&good).send().assert_error(StatusCode::UNAUTHORIZED);
    // `application/x-ndjson` is JSON Lines too.
    let r = srv.authed("POST", "/api/link-statements").header("content-type", "application/x-ndjson; charset=utf-8").body(&good).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // Unknown objects and wrong methods.
    srv.authed("GET", "/api/link-statements/stmt_nope").send().assert_error(StatusCode::NOT_FOUND);
    srv.authed("POST", "/api/link-statements/stmt_nope/withdraw").send().assert_error(StatusCode::NOT_FOUND);
    srv.authed("GET", "/api/link-statements/x/withdraw").send().assert_error(StatusCode::METHOD_NOT_ALLOWED);
    srv.authed("GET", "/api/bundle-checks/1").send().assert_error(StatusCode::NOT_FOUND);
    srv.authed("GET", "/api/bundle-checks/abc").send().assert_error(StatusCode::BAD_REQUEST);
    srv.authed("GET", "/api/link-statements?history=maybe").send().assert_error(StatusCode::BAD_REQUEST);
}

#[test]
fn a_retried_statement_returns_the_stored_result() {
    let s = scratch();
    let srv = Server::start(&s);
    scan(&srv, json!({"operation": "verify", "targets": [{"path": "docs", "kind": "dir"}]}));
    let body = jsonl(&[header("docs"), json!({"path": "a.txt"})]);
    let first = submit(&srv, "/api/link-statements?request_id=r-1", &body);
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    let again = submit(&srv, "/api/link-statements?request_id=r-1", &body);
    assert_eq!((again.status, again.json()), (StatusCode::OK, first.json()));
    assert_eq!(srv.get_json("/api/link-statements").as_array().unwrap().len(), 1, "accepted once");
    assert_eq!(srv.get_json("/api/history").as_array().unwrap().len(), 1);
    // The same request ID with another statement.
    let other = jsonl(&[header("docs"), json!({"path": "b.txt"})]);
    let msg = submit(&srv, "/api/link-statements?request_id=r-1", &other).assert_error(StatusCode::CONFLICT);
    assert!(msg.contains("already used"), "{msg}");
    // A rejected statement records no result: its retry runs anew.
    let bad = jsonl(&[header("docs"), json!({"path": "nope.txt"})]);
    rejection(submit(&srv, "/api/link-statements?request_id=r-2", &bad));
    let r = submit(&srv, "/api/link-statements?request_id=r-2", &other);
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

#[test]
fn a_bundle_check_request_is_validated() {
    let s = scratch();
    let srv = Server::start(&s);
    scan(&srv, json!({"operation": "verify", "targets": [{"path": "", "kind": "dir"}]}));
    let id = declare(&srv)["id"].as_str().unwrap().to_owned();
    let post = |body: Value| srv.authed("POST", "/api/scans").json(&body).send();
    let docs = json!([{"path": "docs", "kind": "dir"}]);
    post(json!({"operation": "inventory", "targets": docs, "bundle": id})).assert_error(StatusCode::BAD_REQUEST);
    post(json!({"operation": "check", "targets": [{"path": "docs", "kind": "dir", "depth": 0}], "bundle": id}))
        .assert_error(StatusCode::BAD_REQUEST);
    post(json!({"operation": "check", "targets": docs, "bundle": "stmt_nope"})).assert_error(StatusCode::NOT_FOUND);
    assert_eq!(srv.get_json("/api/scans").as_array().unwrap().len(), 1, "nothing was queued");

    // A requested comparison Blob on a file target.
    let a = srv.get_json("/api/location?path=docs/a.txt")["current"]["blob"].as_str().unwrap().to_owned();
    let check = scan(&srv, json!({"operation": "check", "targets": [{"path": "docs/b.txt", "kind": "file", "compare_blob": a}]}));
    let scan_view = srv.get_json(&format!("/api/scans/{check}"));
    assert_eq!(scan_view["scan"]["targets"][0]["compare_blob"], a.as_str());
    assert_eq!(scan_view["bundle_check"], Value::Null);
    let events = srv.get_json("/api/location?path=docs/b.txt")["events"].clone();
    let read = events.as_array().unwrap().iter().find(|e| e["kind"] == "read").unwrap();
    assert!(read["summary"].as_str().unwrap().contains(&format!("not the requested {a}")), "{read}");
    post(json!({"operation": "check", "targets": [{"path": "docs", "kind": "dir", "compare_blob": a}]})).assert_error(StatusCode::BAD_REQUEST);
    post(json!({"operation": "check", "targets": [{"path": "docs/b.txt", "kind": "file", "compare_blob": "blob_nope"}]}))
        .assert_error(StatusCode::NOT_FOUND);
}

/// Run `filestore link` with `statement` on standard input.
fn cli_link(catalog: &std::path::Path, statement: &str) -> std::process::Output {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new(env!("CARGO_BIN_EXE_filestore"))
        .arg("link")
        .arg("--catalog")
        .arg(catalog)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(statement.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn the_cli_submits_a_statement_from_standard_input() {
    let s = scratch();
    let catalog = s.catalog.to_str().unwrap();
    common::cli(&["init", "--catalog", catalog, "--root", s.root.to_str().unwrap()]);
    common::cli(&["scan", "--catalog", catalog, "verify", "docs"]);

    let out = cli_link(&s.catalog, &jsonl(&[header("docs"), json!({"path": "a.txt"}), json!({"path": "gone.txt"})]));
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("rejected and nothing was recorded"), "{err}");
    assert!(err.contains("line 3: location_unknown: there is no current occurrence at docs/gone.txt"), "{err}");
    assert!(out.stdout.is_empty());

    let out = cli_link(&s.catalog, &jsonl(&[header("docs"), json!({"path": "a.txt"}), json!({"path": "b.txt"})]));
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let accepted: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((accepted["bundle"].as_bool(), accepted["links"].as_i64()), (Some(true), Some(2)), "{accepted}");

    let srv = Server::start(&s);
    let list = srv.get_json("/api/link-statements?history=true");
    assert_eq!(list.as_array().unwrap().len(), 1, "only the accepted statement: {list}");
    assert_eq!(list[0]["id"], accepted["id"]);
}

#[test]
fn the_files_below_a_directory_say_whether_each_would_resolve() {
    let s = scratch();
    std::fs::create_dir_all(s.root.join("docs/sub")).unwrap();
    std::fs::write(s.root.join("docs/sub/d.txt"), b"delta\n").unwrap();
    std::os::unix::fs::symlink("a.txt", s.root.join("docs/link")).unwrap();
    // Siblings that sort after the directory's prefix `docs/`: not below it.
    std::fs::create_dir_all(s.root.join("docs2")).unwrap();
    std::fs::write(s.root.join("docs2/x.txt"), b"x-ray\n").unwrap();
    std::fs::write(s.root.join("e.txt"), b"echo\n").unwrap();
    // A directory that cannot be listed; its mode is restored however the
    // test ends, or the scratch tree could not be removed.
    std::fs::create_dir_all(s.root.join("docs/locked")).unwrap();
    std::fs::write(s.root.join("docs/locked/z.txt"), b"zulu\n").unwrap();
    let _locked = Locked::new(s.root.join("docs/locked"));
    let srv = Server::start(&s);
    scan(&srv, json!({"operation": "inventory", "targets": [{"path": "", "kind": "dir"}]}));
    scan(&srv, json!({"operation": "verify", "targets": [{"path": "docs/a.txt", "kind": "file"}, {"path": "docs/sub/d.txt", "kind": "file"}]}));
    // d.txt touched after it was verified; a directory that is not listed.
    let d = std::fs::File::options().write(true).open(s.root.join("docs/sub/d.txt")).unwrap();
    d.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
    drop(d);
    std::fs::create_dir(s.root.join("docs/new")).unwrap();
    scan(&srv, json!({"operation": "inventory", "targets": [{"path": "docs", "kind": "dir"}]}));
    std::fs::write(s.root.join("docs/new/e.txt"), b"echo\n").unwrap();
    std::fs::create_dir(s.root.join("docs/newer")).unwrap();
    scan(&srv, json!({"operation": "inventory", "targets": [{"path": "docs", "kind": "dir", "depth": 0}]}));

    let v = srv.get_json("/api/files?path=docs");
    assert_eq!(
        v,
        json!({
            "path": "docs",
            "files": [
                {"path": "a.txt", "reason": null, "message": null},
                {"path": "b.txt", "reason": "occurrence_unidentified", "message": "the file at docs/b.txt was never verified"},
                {"path": "sub/d.txt", "reason": "modified_since_verification",
                 "message": "the modification time of docs/sub/d.txt differs from the read that verified it"},
            ],
            "total": 3,
            "unresolved": 2,
            "truncated": false,
            "others": 1,
            // e.txt is not known yet: `new` changed since it was listed;
            // `locked` could not be listed.
            "incomplete": [
                {"path": "locked", "status": "unlisted", "issue": "open failed: EACCES"},
                {"path": "new", "status": "stale", "issue": null},
                {"path": "newer", "status": "unlisted", "issue": null},
            ],
            "incomplete_total": 3,
        })
    );
    // What a statement of those files gets: the same reasons, line by line.
    let lines: Vec<Value> = std::iter::once(header("docs"))
        .chain(v["files"].as_array().unwrap().iter().map(|f| json!({"path": f["path"]})))
        .collect();
    let (_, failures) = rejection(submit(&srv, "/api/link-statements", &jsonl(&lines)));
    let got: Vec<(Value, Value, Value)> =
        failures.as_array().unwrap().iter().map(|f| (f["path"].clone(), f["reason"].clone(), f["message"].clone())).collect();
    let want: Vec<(Value, Value, Value)> = v["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| !f["reason"].is_null())
        .map(|f| (f["path"].clone(), f["reason"].clone(), f["message"].clone()))
        .collect();
    assert_eq!(got, want);

    // Below the root, paths are root-relative; the cap.
    let root = srv.get_json("/api/files?path=");
    let paths: Vec<&str> = root["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect();
    assert_eq!(paths, vec!["c.txt", "docs/a.txt", "docs/b.txt", "docs/sub/d.txt", "docs2/x.txt", "e.txt"]);
    let cut = srv.get_json("/api/files?path=docs&limit=1");
    assert_eq!(cut["files"], json!([{"path": "a.txt", "reason": null, "message": null}]));
    assert_eq!((cut["total"].as_u64(), cut["unresolved"].as_u64(), cut["truncated"].as_bool()), (Some(3), Some(2), Some(true)));
    assert_eq!(srv.get_json("/api/files?path=docs&limit=100000")["truncated"], false);

    // Errors, in the error shape; the token.
    for (q, status) in [
        ("path=docs&limit=0", StatusCode::BAD_REQUEST),
        ("path=docs&limit=100001", StatusCode::BAD_REQUEST),
        ("path=docs&limit=many", StatusCode::BAD_REQUEST),
        ("path=docs/../c.txt", StatusCode::BAD_REQUEST),
        ("path=docs/a.txt", StatusCode::BAD_REQUEST),
        ("path=nowhere", StatusCode::NOT_FOUND),
    ] {
        srv.authed("GET", &format!("/api/files?{q}")).send().assert_error(status);
    }
    let msg = srv.authed("GET", "/api/files?path=nowhere").send().assert_error(StatusCode::NOT_FOUND);
    assert_eq!(msg, "not found: current directory \"nowhere\"");
    srv.request("GET", "/api/files?path=docs").send().assert_error(StatusCode::UNAUTHORIZED);
}

/// A directory at mode 000 while this lives, at 755 again when it is
/// dropped, also when a test fails.
struct Locked(std::path::PathBuf);

impl Locked {
    fn new(dir: std::path::PathBuf) -> Locked {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        Locked(dir)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

#[test]
fn a_bundle_check_suggestion_is_accepted_through_the_api() {
    let s = scratch();
    let srv = Server::start(&s);
    scan(&srv, json!({"operation": "verify", "targets": [{"path": "", "kind": "dir"}]}));
    let id = declare(&srv)["id"].as_str().unwrap().to_owned();
    // a.txt touched: what the catalog holds about it changes.
    let f = std::fs::File::options().write(true).open(s.root.join("docs/a.txt")).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
    drop(f);
    scan(&srv, json!({"operation": "inventory", "targets": [{"path": "docs", "kind": "dir", "depth": 0}]}));
    let all = srv.get_json("/api/suggestions");
    let sug = all.as_array().unwrap().iter().find(|s| s["advisor"] == "bundle-checks").unwrap_or_else(|| panic!("{all}"));
    assert_eq!(
        sug["action"],
        json!({"type": "scan", "operation": "check", "targets": [{"path": "docs", "kind": "dir"}], "extractors": [], "bundle": id})
    );
    assert_eq!(sug["evidence"], json!([{"path": "docs/a.txt", "detail": "changed in publication #2"}]));
    // Every other scan suggestion names no bundle.
    assert!(all.as_array().unwrap().iter().filter(|s| s["advisor"] != "bundle-checks" && s["action"]["type"] == "scan").all(|s| s["action"]["bundle"].is_null()));

    let r = srv.authed("POST", &format!("/api/suggestions/{}/accept", sug["id"].as_str().unwrap())).json(&json!({"request_id": "b-1"})).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let scan_id = r.json()["id"].as_i64().unwrap();
    srv.wait_idle();
    let v = srv.get_json(&format!("/api/scans/{scan_id}"));
    assert_eq!((v["scan"]["bundle"].as_str(), v["scan"]["advisor"].as_str()), (Some(id.as_str()), Some("bundle-checks")), "{v}");
    assert_eq!(v["proposal"]["action"]["bundle"], id.as_str());
    assert_eq!(v["bundle_check"]["state"], "intact");
    assert!(!srv.get_json("/api/suggestions").as_array().unwrap().iter().any(|s| s["advisor"] == "bundle-checks"), "the check is current");
}

#[test]
fn a_check_is_dismissed_and_restored_through_the_api() {
    let s = scratch();
    let srv = Server::start(&s);
    scan(&srv, json!({"operation": "verify", "targets": [{"path": "", "kind": "dir"}]}));
    let id = declare(&srv)["id"].as_str().unwrap().to_owned();
    // Checked at the root by mistake: a.txt and b.txt are missing there.
    let wrong = scan(&srv, json!({"operation": "check", "targets": [{"path": "", "kind": "dir"}], "bundle": id}));
    assert_eq!(srv.get_json(&format!("/api/scans/{wrong}"))["bundle_check"]["state"], "damaged");
    let post = |path: &str, body: Value| srv.authed("POST", path).json(&body).send();
    let dismiss = format!("/api/link-statements/{id}/dismiss");
    let undo = format!("/api/link-statements/{id}/undo-dismiss");

    let r = post(&dismiss, json!({"base": "", "scan": wrong, "request_id": "d-1"}));
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let op = r.json()["op"].as_str().unwrap().to_owned();
    assert!(op.starts_with("op_"));
    // A retry returns the recorded result; the ID with another payload is refused.
    assert_eq!(post(&dismiss, json!({"base": "", "scan": wrong, "request_id": "d-1"})).json(), json!({"op": op}));
    post(&dismiss, json!({"base": "docs", "scan": wrong, "request_id": "d-1"})).assert_error(StatusCode::CONFLICT);
    // Again with no request ID: nothing changes.
    assert_eq!(post(&dismiss, json!({"base": "", "scan": wrong})).json(), json!({"op": null}));
    let checks = srv.get_json(&format!("/api/link-statements/{id}"))["checks"].clone();
    assert_eq!((checks[0]["base"].as_str(), checks[0]["dismissed"].as_bool()), (Some(""), Some(true)), "{checks}");
    assert_eq!(srv.get_json(&format!("/api/scans/{wrong}"))["bundle_check"]["dismissed"], true);
    assert_eq!(srv.get_json(&format!("/api/bundle-checks/{wrong}"))["state"], "damaged", "the check itself stays");

    let r = post(&undo, json!({"base": "", "request_id": "u-1"}));
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.json()["op"].as_str().unwrap().starts_with("op_"));
    assert_eq!(post(&undo, json!({"base": ""})).json(), json!({"op": null}), "nothing left to undo");
    assert_eq!(srv.get_json(&format!("/api/link-statements/{id}"))["checks"][0]["dismissed"], false);
    let history = srv.get_json("/api/history");
    let kinds: Vec<&str> = history.as_array().unwrap().iter().map(|o| o["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, vec!["undo_bundle_check_dismissal", "dismiss_bundle_check", "submit_link_statement"]);
    assert_eq!(history[1]["summary"], format!("Dismissed the check of bundle {id} at the root (scan #{wrong})"));
    assert_eq!(
        history[1]["changes"],
        json!([{"entity": {"bundle": id, "base": ""}, "before": null, "after": {"scan": wrong}}])
    );

    // Errors, in the error shape. An intact check is not dismissed.
    let right = scan(&srv, json!({"operation": "verify", "targets": [{"path": "docs", "kind": "dir"}], "bundle": id}));
    let msg = post(&dismiss, json!({"base": "docs", "scan": right})).assert_error(StatusCode::CONFLICT);
    assert!(msg.contains("is intact: only a damaged or unresolved check is dismissed"), "{msg}");
    post(&dismiss, json!({"base": "", "scan": wrong + 1})).assert_error(StatusCode::CONFLICT);
    post(&dismiss, json!({"base": "nowhere", "scan": wrong})).assert_error(StatusCode::NOT_FOUND);
    post("/api/link-statements/stmt_nope/dismiss", json!({"base": "", "scan": wrong})).assert_error(StatusCode::NOT_FOUND);
    post(&dismiss, json!({"base": ""})).assert_error(StatusCode::BAD_REQUEST);
    post(&dismiss, json!({"base": "../x", "scan": wrong})).assert_error(StatusCode::BAD_REQUEST);
    srv.request("POST", &dismiss).json(&json!({"base": "", "scan": wrong})).send().assert_error(StatusCode::UNAUTHORIZED);
    srv.authed("GET", &undo).send().assert_error(StatusCode::METHOD_NOT_ALLOWED);
}
