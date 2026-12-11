//! Manifests and converters through the API, as doc/API.md describes them.

mod common;

use common::{Server, scratch};
use serde_json::{Value, json};
use ureq::http::StatusCode;

fn scan(srv: &Server, body: Value) -> i64 {
    let r = srv.authed("POST", "/api/scans").json(&body).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    srv.wait_idle();
    r.json()["id"].as_i64().unwrap()
}

/// `path` URL-encoded for a query string.
fn q(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

const LIST: &str = "{\"name\": \"a.txt\", \"size\": 6, \"big\": 123456789012345678901234567890}\n{\"name\": \"b.txt\", \"size\": 6}\n{\"name\": \"c.txt\", \"tags\": [\"x\"]}\n";

#[test]
fn a_manifest_is_made_and_read_through_the_api() {
    let s = scratch();
    std::fs::write(s.root.join("docs/files.jsonl"), LIST).unwrap();
    let srv = Server::start(&s);
    let id = scan(
        &srv,
        json!({"operation": "verify", "targets": [{"path": "", "kind": "dir"}, {"path": "docs/files.jsonl", "kind": "file", "manifests": [{"extractor": "jsonl"}]}]}),
    );
    let detail = srv.get_json(&format!("/api/scans/{id}"));
    assert_eq!(detail["scan"]["summary"]["counts"]["manifests"], 1, "{detail}");
    assert_eq!(detail["scan"]["targets"][1]["manifests"], json!([{"extractor": "jsonl", "config": {}}]));
    assert_eq!(detail["scan"]["policy"]["manifests"], json!([{"kind": "builtin", "name": "jsonl", "version": "1", "config": "{}"}]));

    // From a path to its manifests, and from its Blob.
    let page = srv.get_json(&format!("/api/manifests?path={}", q("docs/files.jsonl")));
    assert_eq!((&page["total"], &page["offset"], &page["limit"]), (&json!(1), &json!(0), &json!(2000)), "{page}");
    let list = &page["manifests"];
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    let m = &list[0];
    let mid = m["id"].as_str().unwrap().to_owned();
    assert_eq!(
        (&m["kind"], &m["name"], &m["version"], &m["config"], &m["records"], &m["converter"], &m["paths"]),
        (&json!("builtin"), &json!("jsonl"), &json!("1"), &json!("{}"), &json!(3), &Value::Null, &json!(["docs/files.jsonl"]))
    );
    let blob = m["blob"].as_str().unwrap().to_owned();
    // The scan's view lists the manifests it made.
    assert_eq!((&detail["manifests"][0]["id"], &detail["manifests_total"]), (&json!(mid), &json!(1)));
    assert_eq!(detail["manifests"].as_array().unwrap().len(), 1);
    // One that renders nothing lists none, and says why.
    let failed = scan(&srv, json!({"operation": "verify", "targets": [{"path": "docs/files.jsonl", "kind": "file", "manifests": [{"extractor": "json"}]}]}));
    let failed = srv.get_json(&format!("/api/scans/{failed}"));
    assert_eq!((&failed["manifests"], &failed["manifests_total"]), (&json!([]), &json!(0)));
    assert!(failed["diagnostics"][0]["message"].as_str().unwrap().starts_with("json: no manifest: "), "{failed}");
    assert_eq!(srv.get_json(&format!("/api/manifests?blob={blob}"))["manifests"][0]["id"], mid);
    assert_eq!(srv.get_json("/api/manifests")["manifests"].as_array().unwrap().len(), 1);
    assert_eq!(srv.get_json(&format!("/api/manifests/{mid}"))["records"], 3);
    assert_eq!(srv.get_json(&format!("/api/blobs/{blob}"))["manifests"][0]["id"], mid);
    assert_eq!(srv.get_json(&format!("/api/location?path={}", q("docs/files.jsonl")))["manifests"][0]["id"], mid);
    assert_eq!(srv.get_json(&format!("/api/manifests?path={}", q("docs/a.txt"))), json!({"manifests": [], "total": 0, "offset": 0, "limit": 2000}));
    // A filter on a current path or the rendering, and pages.
    let ids = |query: &str| -> Value {
        let p = srv.get_json(&format!("/api/manifests?{query}"));
        json!({"total": p["total"], "ids": p["manifests"].as_array().unwrap().iter().map(|m| m["id"].clone()).collect::<Vec<_>>()})
    };
    assert_eq!(ids("q=FILES.json"), json!({"total": 1, "ids": [mid]}), "ASCII letters regardless of case");
    assert_eq!(ids("q=jsonl"), json!({"total": 1, "ids": [mid]}));
    assert_eq!(ids("q=jsonl%201"), json!({"total": 1, "ids": [mid]}), "name and version");
    assert_eq!(ids("q=nothing"), json!({"total": 0, "ids": []}));
    assert_eq!(ids("q=%25"), json!({"total": 0, "ids": []}), "a % is literal");
    assert_eq!(ids("offset=1"), json!({"total": 1, "ids": []}));
    assert_eq!(ids("limit=1"), json!({"total": 1, "ids": [mid]}));
    for query in ["limit=0", "limit=2001", "offset=-1"] {
        srv.authed("GET", &format!("/api/manifests?{query}")).send().assert_error(StatusCode::BAD_REQUEST);
    }

    // Records, paged, as stored: a number too large for a 64-bit float
    // keeps its digits.
    let r = srv.authed("GET", &format!("/api/manifests/{mid}/records?limit=2")).send();
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("\"big\":123456789012345678901234567890"), "{}", r.body);
    let page = r.json();
    assert_eq!((&page["manifest"], &page["total"], &page["offset"], &page["limit"]), (&json!(mid), &json!(3), &json!(0), &json!(2)));
    assert_eq!(page["records"][1], json!({"ordinal": 1, "data": {"name": "b.txt", "size": 6}, "links": [], "links_total": 0}));
    let next = srv.get_json(&format!("/api/manifests/{mid}/records?offset=2&limit=2"));
    assert_eq!(next["records"], json!([{"ordinal": 2, "data": {"name": "c.txt", "tags": ["x"]}, "links": [], "links_total": 0}]));
    // Filters.
    let ordinals = |query: &str| -> Value {
        let p = srv.get_json(&format!("/api/manifests/{mid}/records?{query}"));
        json!({"total": p["total"], "ordinals": p["records"].as_array().unwrap().iter().map(|r| r["ordinal"].clone()).collect::<Vec<_>>()})
    };
    assert_eq!(ordinals(&format!("path={}", q("$.size"))), json!({"total": 2, "ordinals": [0, 1]}));
    assert_eq!(ordinals(&format!("path={}&equals={}", q("$.name"), q("\"b.txt\""))), json!({"total": 1, "ordinals": [1]}));
    assert_eq!(ordinals(&format!("path={}&equals=6", q("$.size"))), json!({"total": 2, "ordinals": [0, 1]}));
    assert_eq!(ordinals(&format!("contains={}", q("\"x\""))), json!({"total": 1, "ordinals": [2]}));
    // One element of each record, instead of the records.
    let names = srv.get_json(&format!("/api/manifests/{mid}/records?select={}&limit=2&offset=1", q("$.size")));
    assert_eq!((&names["records"], &names["total"]), (&json!([]), &json!(3)));
    assert_eq!(names["values"], json!([{"ordinal": 1, "found": true, "value": 6}, {"ordinal": 2, "found": false, "value": null}]));
    assert_eq!(srv.get_json(&format!("/api/manifests/{mid}/records"))["values"], json!([]));
    // Without the data, for a view that refreshes the links alone.
    let bare = srv.get_json(&format!("/api/manifests/{mid}/records?data=false&limit=1"));
    assert_eq!(bare["records"], json!([{"ordinal": 0, "links": [], "links_total": 0}]));
    // A bad path, a value that is not JSON, and a bad page are 400s in the
    // error shape; an unknown manifest is 404.
    for (query, says) in [
        (format!("path={}", q("$.tags[")), "not a JSON path"),
        (format!("select={}", q("name")), "not a JSON path"),
        (format!("path={}&equals=b.txt", q("$.name")), "not a JSON value"),
        ("equals=1".to_string(), "give `path` too"),
        ("limit=0".to_string(), "`limit`"),
        ("offset=x".to_string(), "offset"),
    ] {
        let msg = srv.authed("GET", &format!("/api/manifests/{mid}/records?{query}")).send().assert_error(StatusCode::BAD_REQUEST);
        assert!(msg.contains(says), "{query}: {msg}");
    }
    srv.authed("GET", "/api/manifests/manifest_nope/records").send().assert_error(StatusCode::NOT_FOUND);
    srv.authed("GET", "/api/manifests/manifest_nope").send().assert_error(StatusCode::NOT_FOUND);
    srv.authed("GET", &format!("/api/manifests?path={}", q("docs/none"))).send().assert_error(StatusCode::NOT_FOUND);
    srv.authed("GET", &format!("/api/manifests?path=c.txt&blob={blob}")).send().assert_error(StatusCode::BAD_REQUEST);
    // Every route needs the token.
    srv.request("GET", &format!("/api/manifests/{mid}/records")).send().assert_error(StatusCode::UNAUTHORIZED);
    srv.request("GET", "/api/converters").send().assert_error(StatusCode::UNAUTHORIZED);

    // A statement about the manifest: a failing entry, then one that names
    // the files' records, whose values the links carry.
    let header = json!({"filestore_links": 1, "manifest": mid, "submitter": {"name": "api-test", "version": "1", "configuration": "default"}, "base": "docs"});
    let bad = format!("{header}\n{}\n", json!({"path": "a.txt", "record": 0, "entry": "$.md5"}));
    let r = srv.authed("POST", "/api/link-statements").header("content-type", "application/jsonl").body(&bad).send();
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["failures"][0]["reason"], "entry_unresolved", "{}", r.body);
    let good = format!(
        "{header}\n{}\n{}\n{}\n",
        json!({"path": "a.txt", "record": 0, "entry": "$.name"}),
        json!({"path": "b.txt", "record": 1}),
        json!({"path": "b.txt", "record": 0, "entry": "$.big"})
    );
    let r = srv.authed("POST", "/api/link-statements").header("content-type", "application/jsonl").body(&good).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let stmt = r.json()["id"].as_str().unwrap().to_owned();
    let lines = &srv.get_json(&format!("/api/link-statements/{stmt}"))["lines"];
    assert_eq!(lines[0]["value"], "a.txt");
    assert_eq!(lines[1]["value"], json!({"name": "b.txt", "size": 6}));
    assert_eq!(lines[1]["value_omitted"], false);
    // The views give a value as stored, digits and all.
    let detail = srv.authed("GET", &format!("/api/link-statements/{stmt}")).send();
    assert!(detail.body.contains("\"value\":123456789012345678901234567890"), "{}", detail.body);
    let b = srv.authed("GET", &format!("/api/location?path={}", q("docs/b.txt"))).send();
    assert!(b.body.contains("\"value\":123456789012345678901234567890"), "{}", b.body);
    let blob = b.json()["current"]["blob"].as_str().unwrap().to_owned();
    assert!(srv.authed("GET", &format!("/api/blobs/{blob}")).send().body.contains("\"value\":123456789012345678901234567890"));
    let a = srv.get_json(&format!("/api/location?path={}", q("docs/a.txt")));
    assert_eq!((&a["links"][0]["manifest"], &a["links"][0]["entry"], &a["links"][0]["value"]), (&json!(mid), &json!("$.name"), &json!("a.txt")));

    // A page of records gives the links that name each record, with the
    // files that hold their Blobs, from one request.
    let page = srv.get_json(&format!("/api/manifests/{mid}/records"));
    let b_blob = b.json()["current"]["blob"].clone();
    assert_eq!(
        page["records"][0]["links"],
        json!([
            {"statement": stmt, "bundle": false, "ordinal": 0, "blob": a["current"]["blob"], "path": null, "entry": "$.name", "role": null, "paths": ["docs/a.txt"]},
            {"statement": stmt, "bundle": false, "ordinal": 2, "blob": b_blob, "path": null, "entry": "$.big", "role": null, "paths": ["docs/b.txt"]}
        ])
    );
    assert_eq!((&page["records"][0]["links_total"], &page["records"][1]["links_total"], &page["records"][2]["links_total"]), (&json!(2), &json!(1), &json!(0)));
    assert_eq!(page["records"][1]["links"][0]["ordinal"], 1);
    assert_eq!((&page["links_to_manifest"], &page["links_to_manifest_total"]), (&json!([]), &json!(0)));

    // The statements that name the manifest: not a bundle without one.
    let bundle = format!(
        "{}\n{}\n",
        json!({"filestore_links": 1, "submitter": {"name": "api-test", "version": "1", "configuration": "default"}, "base": "docs", "bundle": true}),
        json!({"path": "a.txt"})
    );
    let r = srv.authed("POST", "/api/link-statements").header("content-type", "application/jsonl").body(&bundle).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(srv.get_json("/api/link-statements").as_array().unwrap().len(), 2);
    let naming = srv.get_json(&format!("/api/link-statements?manifest={mid}"));
    let ids: Vec<&str> = naming.as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [stmt.as_str()]);
    assert_eq!(naming[0]["manifest"], json!(mid));
    srv.authed("POST", &format!("/api/link-statements/{stmt}/withdraw")).send();
    assert_eq!(srv.get_json(&format!("/api/link-statements?manifest={mid}")), json!([]));
    assert_eq!(srv.get_json(&format!("/api/link-statements?manifest={mid}&history=true"))[0]["status"], "withdrawn");
    srv.authed("GET", "/api/link-statements?manifest=manifest_nope").send().assert_error(StatusCode::NOT_FOUND);
}

const SCRIPT: &str = "# /// script\n# dependencies = []\n# ///\nprint('{}')\n";

#[test]
fn converters_are_registered_and_read_through_the_api() {
    let s = scratch();
    let srv = Server::start(&s);
    let register = |body: Value| srv.authed("POST", "/api/converters").json(&body).send();
    let r = register(json!({"name": "ia-files", "version": "1", "script": SCRIPT, "request_id": "c-1"}));
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let first = r.json();
    assert_eq!((&first["name"], &first["version"]), (&json!("ia-files"), &json!("1")));
    let op = first["op"].as_str().unwrap().to_owned();
    // An identical retry returns the recorded result; the ID reused for
    // another payload is 409.
    assert_eq!(register(json!({"name": "ia-files", "version": "1", "script": SCRIPT, "request_id": "c-1"})).json(), first);
    register(json!({"name": "ia-files", "version": "2", "script": SCRIPT, "request_id": "c-1"})).assert_error(StatusCode::CONFLICT);
    // The same text again changes nothing; other text is 409.
    assert_eq!(register(json!({"name": "ia-files", "version": "1", "script": SCRIPT})).json()["op"], Value::Null);
    let msg = register(json!({"name": "ia-files", "version": "1", "script": format!("{SCRIPT}print(2)\n")})).assert_error(StatusCode::CONFLICT);
    assert!(msg.contains("a changed script is a new version"), "{msg}");
    // A script without a PEP 723 `script` block is refused.
    let msg = register(json!({"name": "ia-files", "version": "3", "script": "print(2)\n"})).assert_error(StatusCode::BAD_REQUEST);
    assert!(msg.contains("needs a PEP 723 `# /// script` block"), "{msg}");
    register(json!({"name": "IA files", "version": "1", "script": SCRIPT})).assert_error(StatusCode::BAD_REQUEST);
    register(json!({"name": "ia-files", "version": "3", "script": ""})).assert_error(StatusCode::BAD_REQUEST);
    register(json!({"name": "ia-files", "version": "3"})).assert_error(StatusCode::BAD_REQUEST);
    // A script near the limit fits the body, escapes and all.
    let large = format!("{SCRIPT}{}", "\"\\\n".repeat((converter_limit() - SCRIPT.len()) / 3));
    let r = register(json!({"name": "large", "version": "1", "script": large}));
    assert_eq!(r.status, StatusCode::OK, "{}", &r.body[..r.body.len().min(300)]);

    let list = srv.get_json("/api/converters");
    let listed: Vec<(&str, &str)> = list.as_array().unwrap().iter().map(|c| (c["name"].as_str().unwrap(), c["version"].as_str().unwrap())).collect();
    assert_eq!(listed, [("ia-files", "1"), ("large", "1")]);
    assert_eq!(list[0]["op"], op.as_str());
    assert_eq!(list[0]["bytes"], SCRIPT.len());
    assert!(list[0].get("script").is_none(), "the list leaves the scripts out");
    let d = srv.get_json("/api/converters/ia-files/1");
    assert_eq!((&d["script"], &d["manifests"]), (&json!(SCRIPT), &json!(0)));
    srv.authed("GET", "/api/converters/ia-files/2").send().assert_error(StatusCode::NOT_FOUND);
    let history = srv.get_json("/api/history");
    assert_eq!(history[1]["kind"], "register_converter", "{history}");
    assert_eq!(history[1]["changes"][0]["entity"], json!({"converter": "ia-files", "version": "1"}));
    // A scan that names a converter not registered is 404; one that names
    // a converter in a check is 400.
    let file = |m: Value| json!({"operation": "verify", "targets": [{"path": "c.txt", "kind": "file", "manifests": [m]}]});
    srv.authed("POST", "/api/scans").json(&file(json!({"converter": "ia-files", "version": "9"}))).send().assert_error(StatusCode::NOT_FOUND);
    let mut check = file(json!({"converter": "ia-files", "version": "1"}));
    check["operation"] = json!("check");
    srv.authed("POST", "/api/scans").json(&check).send().assert_error(StatusCode::BAD_REQUEST);
}

/// The largest script a converter may have, as `converter.rs` says.
fn converter_limit() -> usize {
    1 << 20
}

const FILES_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<files>
  <file name="a.txt" source="original"><size>6</size><format>Text</format></file>
  <file name="b.txt" source="original"><size>6</size><format>Text</format></file>
</files>
"#;

#[test]
fn the_example_converter_runs_through_the_api() {
    if !std::process::Command::new("uv").arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: `uv` is not installed");
        return;
    }
    let s = common::scratch_named("uv-api");
    std::fs::write(s.root.join("docs/docs_files.xml"), FILES_XML).unwrap();
    let srv = Server::start(&s);
    let script = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/converters/ia_files.py")).unwrap();
    let r = srv.authed("POST", "/api/converters").json(&json!({"name": "ia-files", "version": "1", "script": script})).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let id = scan(
        &srv,
        json!({"operation": "verify", "targets": [{"path": "docs/docs_files.xml", "kind": "file",
               "manifests": [{"converter": "ia-files", "version": "1"}]}]}),
    );
    let detail = srv.get_json(&format!("/api/scans/{id}"));
    assert_eq!(detail["scan"]["summary"]["counts"]["manifests"], 1, "{detail}");
    let m = &srv.get_json(&format!("/api/manifests?path={}", q("docs/docs_files.xml")))["manifests"][0];
    assert_eq!((&m["kind"], &m["converter"], &m["records"]), (&json!("converter"), &json!({"name": "ia-files", "version": "1"}), &json!(2)));
    let records = srv.get_json(&format!("/api/manifests/{}/records", m["id"].as_str().unwrap()));
    assert_eq!(records["records"][1]["data"], json!({"name": "b.txt", "source": "original", "format": "Text", "size": 6}));
    assert_eq!(srv.get_json("/api/converters/ia-files/1")["manifests"], 1);
}

/// Run `filestore` with `input` on standard input.
fn cli_input(args: &[&str], input: &str) -> std::process::Output {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new(env!("CARGO_BIN_EXE_filestore"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

/// Run `filestore`; it must fail. Returns its standard error.
fn refused(args: &[&str]) -> String {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_filestore")).args(args).output().unwrap();
    assert!(!out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stdout));
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn the_cli_registers_and_lists_converters_and_renders_manifests() {
    let s = common::scratch_named("uv-cli");
    std::fs::write(s.root.join("docs/files.jsonl"), LIST).unwrap();
    std::fs::write(s.root.join("docs/docs_files.xml"), FILES_XML).unwrap();
    let catalog = s.catalog.to_str().unwrap();
    common::cli(&["init", "--catalog", catalog, "--root", s.root.to_str().unwrap()]);
    let script = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/converters/ia_files.py")).unwrap();
    let add = ["converter", "add", "--catalog", catalog, "--name", "ia-files", "--version", "1"];
    let out = cli_input(&add, &script);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let registered: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(registered["op"].as_str().unwrap().starts_with("op_"), "{registered}");
    // Again: nothing changes, and it says so.
    let out = cli_input(&add, &script);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("registered with this script already"));
    let out = cli_input(&add, &format!("{script}print(1)\n"));
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("a changed script is a new version"));
    let out = cli_input(&["converter", "add", "--catalog", catalog, "--name", "Bad Name", "--version", "1"], &script);
    assert!(!out.status.success());
    let listed = common::cli(&["converter", "list", "--catalog", catalog]);
    let listed = String::from_utf8_lossy(&listed.stdout);
    assert!(listed.starts_with(&format!("ia-files 1  {} bytes, 0 manifest(s), registered ", script.len())), "{listed}");

    // A Verify that renders a file as a manifest, and one that fails, with
    // the reason printed.
    let out = common::cli(&["scan", "--catalog", catalog, "verify", "docs/files.jsonl", "--manifest", "jsonl"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"manifests\": 1"), "{stdout}");
    let out = common::cli(&["scan", "--catalog", catalog, "verify", "docs/files.jsonl", "--manifest", "json"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("extractor_failed: docs/files.jsonl: json: no manifest: it is not one JSON value"), "{stdout}");
    for (args, says) in [
        (vec!["--manifest", "converter:ia-files"], "converter:NAME@VERSION"),
        (vec!["--manifest", "converter:ia-files@1={x}"], "not JSON"),
        (vec!["--manifest", "xml"], "json and jsonl"),
        (vec!["--manifest", "converter:ia-files@2"], "converter ia-files version 2"),
    ] {
        let mut all = vec!["scan", "--catalog", catalog, "verify", "docs/docs_files.xml"];
        all.extend(args);
        let err = refused(&all);
        assert!(err.contains(says), "{all:?}: {err}");
    }
    assert!(refused(&["scan", "--catalog", catalog, "verify", "--manifest", "jsonl"]).contains("give their paths"));
    assert!(refused(&["scan", "--catalog", catalog, "verify", "docs", "--manifest", "jsonl"]).contains("only a file target"));
    assert!(refused(&["scan", "--catalog", catalog, "check", "docs/files.jsonl", "--manifest", "jsonl"]).contains("only a verify request"));

    if std::process::Command::new("uv").arg("--version").output().is_ok_and(|o| o.status.success()) {
        let out = common::cli(&["scan", "--catalog", catalog, "verify", "docs/docs_files.xml", "--manifest", "converter:ia-files@1"]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("\"manifests\": 1") && stdout.contains("\"extractor_runs\": 1"), "{stdout}");
        let listed = common::cli(&["converter", "list", "--catalog", catalog]);
        assert!(String::from_utf8_lossy(&listed.stdout).contains("1 manifest(s)"));
    } else {
        eprintln!("skipped the converter's run: `uv` is not installed");
    }
}

// ----- a stop request stops a running converter (real `uv`) -----------------

/// The process IDs a converter wrote to `file`, waiting up to a minute.
fn pids_in(file: &std::path::Path) -> Vec<u32> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if let Ok(text) = std::fs::read_to_string(file) {
            let pids: Vec<u32> = text.split_whitespace().filter_map(|w| w.parse().ok()).collect();
            if !pids.is_empty() {
                return pids;
            }
        }
        assert!(std::time::Instant::now() < deadline, "no process ID in {}", file.display());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Whether process `pid` is gone, or a zombie, within five seconds.
fn ends(pid: u32) -> bool {
    let dead = || match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat.rsplit_once(") ").is_some_and(|(_, rest)| rest.starts_with('Z')),
    };
    (0..500).any(|_| {
        dead() || {
            std::thread::sleep(std::time::Duration::from_millis(10));
            false
        }
    })
}

/// A converter that writes its process ID to `file` and sleeps, ignoring
/// SIGTERM.
fn sleeper(file: &std::path::Path) -> String {
    let tmp = file.with_extension("tmp");
    format!(
        "# /// script\n# dependencies = []\n# ///\nimport os, signal, time\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\n\
         with open({tmp:?}, 'w') as f:\n    f.write(str(os.getpid()))\nos.replace({tmp:?}, {file:?})\ntime.sleep(600)\n",
        tmp = tmp.display().to_string(),
        file = file.display().to_string(),
    )
}

#[test]
fn cancelling_a_scan_or_stopping_the_server_stops_a_running_converter() {
    if !std::process::Command::new("uv").arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: `uv` is not installed");
        return;
    }
    let s = common::scratch_named("uv-stop");
    let tmp = tempfile::Builder::new().prefix("stop").tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.local/test-tmp")).unwrap();
    let srv = Server::start(&s);
    let pidfile = tmp.path().join("pid");
    let r = srv.authed("POST", "/api/converters").json(&json!({"name": "sleeper", "version": "1", "script": sleeper(&pidfile)})).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let verify = json!({"operation": "verify", "targets": [{"path": "c.txt", "kind": "file",
                        "manifests": [{"converter": "sleeper", "version": "1"}]}]});

    // Cancel the scan while the converter sleeps.
    let id = srv.authed("POST", "/api/scans").json(&verify).send().json()["id"].as_i64().unwrap();
    let pid = pids_in(&pidfile)[0];
    let started = std::time::Instant::now();
    assert_eq!(srv.authed("POST", &format!("/api/scans/{id}/cancel")).send().json()["cancelled"], "running");
    srv.wait_idle();
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
    assert!(ends(pid), "the converter {pid} outlived the cancellation");
    let detail = srv.get_json(&format!("/api/scans/{id}"));
    assert_eq!(detail["scan"]["summary"]["cancelled"], true, "{detail}");
    let codes: Vec<&str> = detail["diagnostics"].as_array().unwrap().iter().map(|d| d["code"].as_str().unwrap()).collect();
    assert!(codes.contains(&"extractor_cancelled"), "{codes:?}");

    // Stop the server while the converter sleeps: it exits promptly and
    // takes the converter with it.
    std::fs::remove_file(&pidfile).unwrap();
    srv.authed("POST", "/api/scans").json(&verify).send();
    let pid = pids_in(&pidfile)[0];
    let took = srv.terminate(std::time::Duration::from_secs(20));
    assert!(took.is_some_and(|t| t < std::time::Duration::from_secs(10)), "the server took {took:?} to stop");
    assert!(ends(pid), "the converter {pid} outlived the server");
}

#[test]
fn a_sidecar_suggestion_is_accepted_through_the_api() {
    let s = scratch();
    std::fs::write(s.root.join("docs/a.json"), "{\"title\": \"Alpha\"}").unwrap();
    let srv = Server::start(&s);
    scan(
        &srv,
        json!({"operation": "verify", "targets": [{"path": "", "kind": "dir"}, {"path": "docs/a.json", "kind": "file", "manifests": [{"extractor": "json"}]}]}),
    );
    let mid = srv.get_json(&format!("/api/manifests?path={}", q("docs/a.json")))["manifests"][0]["id"].clone();
    let blob = srv.get_json(&format!("/api/location?path={}", q("docs/a.txt")))["current"]["blob"].clone();
    let all = srv.get_json("/api/suggestions");
    let sug = all.as_array().unwrap().iter().find(|x| x["advisor"] == "sidecar-links").unwrap_or_else(|| panic!("{all}")).clone();
    assert_eq!(
        sug["action"],
        json!({"type": "link_statements", "statements": [{"manifest": mid, "base": "docs", "sidecar": "a.json", "path": "a.txt", "blob": blob}]})
    );
    assert_eq!((&sug["priority"], &sug["evidence"][0]["path"]), (&json!(6), &json!("docs/a.txt")));
    let id = sug["id"].as_str().unwrap();
    let r = srv.authed("POST", &format!("/api/suggestions/{id}/accept")).json(&json!({"request_id": "sidecar-1"})).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let accepted = r.json();
    let stmt = accepted["statements"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(accepted["statements"].as_array().unwrap().len(), 1);
    assert_eq!((&accepted["statements"][0]["bundle"], &accepted["statements"][0]["links"]), (&json!(false), &json!(1)));
    // A retry returns the recorded result; the statement is there once.
    let again = srv.authed("POST", &format!("/api/suggestions/{id}/accept")).json(&json!({"request_id": "sidecar-1"})).send();
    assert_eq!(again.json(), accepted);
    let listed = srv.get_json(&format!("/api/link-statements?manifest={}", mid.as_str().unwrap()));
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["submitter"]["name"], "sidecar-links");
    let a = srv.get_json(&format!("/api/location?path={}", q("docs/a.txt")));
    assert_eq!((&a["links"][0]["statement"], &a["links"][0]["record"], &a["links"][0]["value"]), (&json!(stmt), &Value::Null, &Value::Null));
    assert_eq!(srv.get_json("/api/history")[0]["advisor"], "sidecar-links");
    // Converged: not offered again, and accepting it again is 409.
    assert!(srv.get_json("/api/suggestions").as_array().unwrap().iter().all(|x| x["advisor"] != "sidecar-links"));
    let msg = srv.authed("POST", &format!("/api/suggestions/{id}/accept")).send().assert_error(StatusCode::CONFLICT);
    assert!(msg.contains("no longer offered"), "{msg}");
}

/// A converter that writes, to the file its configuration's `tag` names
/// in `dir`, its process ID and that of a `sleep` it starts, ignoring
/// SIGTERM, and then sleeps.
fn tagged_sleeper(dir: &std::path::Path) -> String {
    format!(
        "# /// script\n# dependencies = []\n# ///\nimport json, os, signal, subprocess, sys, time\n\
         signal.signal(signal.SIGTERM, signal.SIG_IGN)\nkid = subprocess.Popen([\"sleep\", \"600\"]).pid\n\
         path = os.path.join({dir:?}, json.loads(sys.argv[1])[\"tag\"])\n\
         with open(path + '.tmp', 'w') as f:\n    f.write(f'{{os.getpid()}} {{kid}}')\nos.replace(path + '.tmp', path)\ntime.sleep(600)\n",
        dir = dir.display().to_string(),
    )
}

#[test]
fn a_stopping_server_starts_no_scan_that_was_waiting() {
    if !std::process::Command::new("uv").arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: `uv` is not installed");
        return;
    }
    let s = common::scratch_named("uv-stop-waiting");
    let tmp = tempfile::Builder::new().prefix("stopw").tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.local/test-tmp")).unwrap();
    let srv = Server::start(&s);
    let r = srv.authed("POST", "/api/converters").json(&json!({"name": "sleeper", "version": "1", "script": tagged_sleeper(tmp.path())})).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let verify = |path: &str, tag: &str, rid: &str| {
        json!({"operation": "verify", "request_id": rid, "targets": [{"path": path, "kind": "file",
               "manifests": [{"converter": "sleeper", "version": "1", "config": {"tag": tag}}]}]})
    };
    // Scan A runs its converter; the request for scan B waits behind it.
    srv.authed("POST", "/api/scans").json(&verify("c.txt", "a", "scan-a")).send();
    let a = pids_in(&tmp.path().join("a"));
    let (answer, took) = std::thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            let r = srv.authed("POST", "/api/scans").json(&verify("docs/a.txt", "b", "scan-b")).send();
            (r.status, r.body)
        });
        std::thread::sleep(std::time::Duration::from_millis(500));
        let started = std::time::Instant::now();
        // SAFETY: a plain system call on the server's process ID.
        unsafe {
            libc::kill(srv.pid() as libc::pid_t, libc::SIGTERM);
        }
        (waiting.join(), started)
    });
    let exited = srv.terminate(std::time::Duration::from_secs(30));
    assert!(exited.is_some(), "the server did not stop");
    assert!(took.elapsed() < std::time::Duration::from_secs(10), "the server took {:?} to stop", took.elapsed());
    // The waiting request was refused (or its connection dropped), and B's
    // converter never started.
    if let Ok((status, body)) = &answer {
        assert_eq!(*status, StatusCode::CONFLICT, "{body}");
        assert!(body.contains("the server is stopping"), "{body}");
    }
    for pid in &a {
        assert!(ends(*pid), "{pid} of scan A outlived the server");
    }
    assert!(!tmp.path().join("b").exists(), "scan B's converter started");

    // After a restart: scan A was cancelled, nothing was abandoned, and no
    // scan B was recorded; sending B again, with the same request ID, makes
    // it once.
    let srv = Server::start(&s);
    let scans = srv.get_json("/api/scans");
    let outcomes: Vec<(String, String)> = scans
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (x["targets"][0]["path"].as_str().unwrap().to_owned(), x["outcome"].as_str().unwrap_or("").to_owned()))
        .collect();
    assert_eq!(outcomes, [("c.txt".to_owned(), "finished_with_gaps".to_owned())]);
    let first = srv.authed("POST", "/api/scans").json(&verify("docs/a.txt", "b", "scan-b")).send().json();
    let b = pids_in(&tmp.path().join("b"));
    assert_eq!(srv.authed("POST", &format!("/api/scans/{}/cancel", first["id"])).send().json()["cancelled"], "running");
    srv.wait_idle();
    for pid in b {
        assert!(ends(pid), "{pid} of scan B outlived its cancellation");
    }
    let again = srv.authed("POST", "/api/scans").json(&verify("docs/a.txt", "b", "scan-b")).send().json();
    assert_eq!(first, again, "a retry with the same request ID returns the scan it made");
    assert_eq!(srv.get_json("/api/scans").as_array().unwrap().len(), 2);
}
