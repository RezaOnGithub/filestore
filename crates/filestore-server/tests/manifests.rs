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
    let list = srv.get_json(&format!("/api/manifests?path={}", q("docs/files.jsonl")));
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    let m = &list[0];
    let mid = m["id"].as_str().unwrap().to_owned();
    assert_eq!(
        (&m["kind"], &m["name"], &m["version"], &m["config"], &m["records"], &m["converter"], &m["paths"]),
        (&json!("builtin"), &json!("jsonl"), &json!("1"), &json!("{}"), &json!(3), &Value::Null, &json!(["docs/files.jsonl"]))
    );
    let blob = m["blob"].as_str().unwrap().to_owned();
    assert_eq!(srv.get_json(&format!("/api/manifests?blob={blob}"))[0]["id"], mid);
    assert_eq!(srv.get_json("/api/manifests").as_array().unwrap().len(), 1);
    assert_eq!(srv.get_json(&format!("/api/manifests/{mid}"))["records"], 3);
    assert_eq!(srv.get_json(&format!("/api/blobs/{blob}"))["manifests"][0]["id"], mid);
    assert_eq!(srv.get_json(&format!("/api/location?path={}", q("docs/files.jsonl")))["manifests"][0]["id"], mid);
    assert_eq!(srv.get_json(&format!("/api/manifests?path={}", q("docs/a.txt"))), json!([]));

    // Records, paged, as stored: a number too large for a 64-bit float
    // keeps its digits.
    let r = srv.authed("GET", &format!("/api/manifests/{mid}/records?limit=2")).send();
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("\"big\":123456789012345678901234567890"), "{}", r.body);
    let page = r.json();
    assert_eq!((&page["manifest"], &page["total"], &page["offset"], &page["limit"]), (&json!(mid), &json!(3), &json!(0), &json!(2)));
    assert_eq!(page["records"][1], json!({"ordinal": 1, "data": {"name": "b.txt", "size": 6}}));
    let next = srv.get_json(&format!("/api/manifests/{mid}/records?offset=2&limit=2"));
    assert_eq!(next["records"], json!([{"ordinal": 2, "data": {"name": "c.txt", "tags": ["x"]}}]));
    // Filters.
    let ordinals = |query: &str| -> Value {
        let p = srv.get_json(&format!("/api/manifests/{mid}/records?{query}"));
        json!({"total": p["total"], "ordinals": p["records"].as_array().unwrap().iter().map(|r| r["ordinal"].clone()).collect::<Vec<_>>()})
    };
    assert_eq!(ordinals(&format!("path={}", q("$.size"))), json!({"total": 2, "ordinals": [0, 1]}));
    assert_eq!(ordinals(&format!("path={}&equals={}", q("$.name"), q("\"b.txt\""))), json!({"total": 1, "ordinals": [1]}));
    assert_eq!(ordinals(&format!("path={}&equals=6", q("$.size"))), json!({"total": 2, "ordinals": [0, 1]}));
    assert_eq!(ordinals(&format!("contains={}", q("\"x\""))), json!({"total": 1, "ordinals": [2]}));
    // A bad path, a value that is not JSON, and a bad page are 400s in the
    // error shape; an unknown manifest is 404.
    for (query, says) in [
        (format!("path={}", q("$.tags[")), "not a JSON path"),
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
    let good = format!("{header}\n{}\n{}\n", json!({"path": "a.txt", "record": 0, "entry": "$.name"}), json!({"path": "b.txt", "record": 1}));
    let r = srv.authed("POST", "/api/link-statements").header("content-type", "application/jsonl").body(&good).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let stmt = r.json()["id"].as_str().unwrap().to_owned();
    let lines = &srv.get_json(&format!("/api/link-statements/{stmt}"))["lines"];
    assert_eq!(lines[0]["value"], "a.txt");
    assert_eq!(lines[1]["value"], json!({"name": "b.txt", "size": 6}));
    assert_eq!(lines[1]["value_omitted"], false);
    let a = srv.get_json(&format!("/api/location?path={}", q("docs/a.txt")));
    assert_eq!((&a["links"][0]["manifest"], &a["links"][0]["entry"], &a["links"][0]["value"]), (&json!(mid), &json!("$.name"), &json!("a.txt")));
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
    let msg = register(json!({"name": "ia-files", "version": "1", "script": "print(2)\n"})).assert_error(StatusCode::CONFLICT);
    assert!(msg.contains("a changed script is a new version"), "{msg}");
    register(json!({"name": "IA files", "version": "1", "script": SCRIPT})).assert_error(StatusCode::BAD_REQUEST);
    register(json!({"name": "ia-files", "version": "3", "script": ""})).assert_error(StatusCode::BAD_REQUEST);
    register(json!({"name": "ia-files", "version": "3"})).assert_error(StatusCode::BAD_REQUEST);
    // A script near the limit fits the body, escapes and all.
    let large = "\"\\\n".repeat(converter_limit() / 3);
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
    let s = scratch();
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
    let m = &srv.get_json(&format!("/api/manifests?path={}", q("docs/docs_files.xml")))[0];
    assert_eq!((&m["kind"], &m["converter"], &m["records"]), (&json!("converter"), &json!({"name": "ia-files", "version": "1"}), &json!(2)));
    let records = srv.get_json(&format!("/api/manifests/{}/records", m["id"].as_str().unwrap()));
    assert_eq!(records["records"][1]["data"], json!({"name": "b.txt", "source": "original", "format": "Text", "size": 6}));
    assert_eq!(srv.get_json("/api/converters/ia-files/1")["manifests"], 1);
}
