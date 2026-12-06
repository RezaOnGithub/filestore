//! Thumbnails through the API and the CLI: requesting them, finding them in
//! views, fetching them, and accepting the suggestion to make missing ones.
//! These need ImageMagick and are skipped, saying so, without it.

mod common;

use std::process::Command;

use common::{Server, cli, scratch};
use serde_json::{Value, json};
use ureq::http::StatusCode;

fn have_magick() -> bool {
    let ok = Command::new("magick").arg("-version").output().is_ok();
    if !ok {
        eprintln!("skipped: magick is not installed");
    }
    ok
}

/// A 640×400 PNG at `path`.
fn picture(path: &std::path::Path) {
    let out = Command::new("magick").args(["-size", "640x400", "gradient:red-blue"]).arg(path).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

fn verify(srv: &Server, extractors: Value) {
    let body = json!({"operation": "verify", "targets": [{"path": "", "kind": "dir"}], "extractors": extractors});
    let r = srv.authed("POST", "/api/scans").json(&body).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    srv.wait_idle();
}

/// Whether `s` has a run of 64 hexadecimal digits, the form of a content
/// digest. (Artifact names hold 16; Blob IDs are base32.)
fn has_digest_like(s: &str) -> bool {
    s.as_bytes().split(|b| !b.is_ascii_hexdigit()).any(|run| run.len() >= 64)
}

#[test]
fn a_thumbnail_is_requested_shown_and_fetched() {
    if !have_magick() {
        return;
    }
    let s = scratch();
    picture(&s.root.join("pic.png"));
    let srv = Server::start(&s);

    verify(&srv, json!([]));
    let current = |path: &str| srv.get_json(&format!("/api/location?path={path}"))["current"].clone();
    assert_eq!(current("pic.png")["thumbnail"], Value::Null, "a Verify without the extractor makes none");

    verify(&srv, json!([{"name": "thumbnail"}]));
    let pic = current("pic.png");
    let blob = pic["blob"].as_str().unwrap().to_owned();
    let name = pic["thumbnail"]["name"].as_str().unwrap_or_else(|| panic!("no thumbnail: {pic}")).to_owned();
    let shown = json!({"blob": blob, "name": name, "override": false});
    assert_eq!(pic["thumbnail"], shown);
    assert!(name.starts_with("thumbnail-") && name.ends_with(".png"), "{name}");
    assert_eq!(current("c.txt")["thumbnail"], Value::Null, "text has no thumbnail");
    let entries = srv.get_json("/api/dir?path=");
    let listed = entries["entries"].as_array().unwrap().iter().find(|e| e["name"] == "pic.png").unwrap();
    assert_eq!(listed["thumbnail"], shown);
    let detail = srv.get_json(&format!("/api/blobs/{blob}"));
    assert_eq!(detail["thumbnail"], shown);
    assert_eq!(detail["thumbnail_override"], Value::Null);

    let url = format!("/api/blobs/{blob}/artifacts/{name}");
    let r = srv.authed("GET", &url).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.header("content-type"), Some("image/png"));
    assert_eq!(r.header("cache-control"), Some("private, max-age=31536000, immutable"));
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    assert!(r.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    let size = |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
    assert_eq!((size(&r.bytes, 16), size(&r.bytes, 20)), (256, 160));
    let head = srv.authed("HEAD", &url).send();
    assert_eq!((head.status, head.bytes.len()), (StatusCode::OK, 0));

    srv.request("GET", &url).send().assert_error(StatusCode::UNAUTHORIZED);

    // A lost file is a 404 until a thumbnail Verify makes it again; views
    // still name it meanwhile.
    let path = s.catalog.join("artifacts").join(&blob).join(&name);
    std::fs::remove_file(&path).unwrap();
    let msg = srv.authed("GET", &url).send().assert_error(StatusCode::NOT_FOUND);
    assert!(msg.contains("missing"), "{msg}");
    assert_eq!(current("pic.png")["thumbnail"], shown);
    verify(&srv, json!([{"name": "thumbnail"}]));
    let again = srv.authed("GET", &url).send();
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(again.bytes, r.bytes, "the same bytes");
    for missing in [
        format!("/api/blobs/{blob}/artifacts/thumbnail-0000000000000000.png"),
        format!("/api/blobs/blob_aaaaaaaaaaaaaaaaaaaaaaaaaa/artifacts/{name}"),
        format!("/api/blobs/{blob}/artifacts/..%2F..%2Ftoken"),
        format!("/api/blobs/{blob}/artifacts/..%2F..%2Fcatalog.sqlite"),
    ] {
        srv.authed("GET", &missing).send().assert_error(StatusCode::NOT_FOUND);
    }

    // No response holds anything shaped like a content digest.
    let scan = srv.get_json("/api/scans")[0]["id"].as_i64().unwrap();
    for path in ["/api/location?path=pic.png", &format!("/api/blobs/{blob}"), &format!("/api/scans/{scan}"), "/api/dir?path="] {
        let body = srv.authed("GET", path).send().body;
        assert!(!has_digest_like(&body), "{path}: {body}");
    }
}

#[test]
fn the_cli_runs_a_verify_with_an_extractor() {
    if !have_magick() {
        return;
    }
    let s = scratch();
    picture(&s.root.join("pic.png"));
    let catalog = s.catalog.to_str().unwrap();
    cli(&["init", "--catalog", catalog, "--root", s.root.to_str().unwrap()]);
    let out = cli(&["scan", "--catalog", catalog, "verify", "--extractor", r#"thumbnail={"size":64}"#]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"extractor_runs\": 1") && stdout.contains("\"extractor_failures\": 0"), "{stdout}");

    let refused = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_filestore")).args(args).output().unwrap();
        assert!(!out.status.success(), "{args:?}");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let err = refused(&["scan", "--catalog", catalog, "check", "--extractor", "thumbnail"]);
    assert!(err.contains("only a verify request"), "{err}");
    let err = refused(&["scan", "--catalog", catalog, "verify", "--extractor", "thumbnail=big"]);
    assert!(err.contains("not JSON"), "{err}");
}

#[test]
fn the_backfill_suggestion_is_accepted_through_the_api() {
    if !have_magick() {
        return;
    }
    let s = scratch();
    picture(&s.root.join("pic.png"));
    let srv = Server::start(&s);
    verify(&srv, json!([{"name": "thumbnail"}]));
    let backfill = || {
        let all = srv.get_json("/api/suggestions");
        all.as_array().unwrap().iter().find(|x| x["advisor"] == "thumbnail-backfill").cloned()
    };
    assert!(backfill().is_none(), "everything that can have a thumbnail has one");

    // Other content: a PNG with bytes after its end, which readers ignore.
    picture(&s.root.join("more.png"));
    let mut f = std::fs::OpenOptions::new().append(true).open(s.root.join("more.png")).unwrap();
    std::io::Write::write_all(&mut f, b"more").unwrap();
    drop(f);
    verify(&srv, json!([]));
    let sug = backfill().expect("more.png lacks a thumbnail");
    assert_eq!(sug["action"]["operation"], "verify");
    assert_eq!(sug["action"]["targets"], json!([{"path": "more.png", "kind": "file"}]));
    assert_eq!(sug["action"]["extractors"], json!([{"name": "thumbnail", "config": {"size": 256}}]));
    let id = sug["id"].as_str().unwrap();
    let r = srv.authed("POST", &format!("/api/suggestions/{id}/accept")).json(&json!({"request_id": "b-1"})).send();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let scan = r.json()["id"].as_i64().unwrap();
    srv.wait_idle();
    let detail = srv.get_json(&format!("/api/scans/{scan}"));
    assert_eq!(detail["scan"]["advisor"], "thumbnail-backfill");
    assert_eq!(detail["scan"]["extractors"], json!([{"name": "thumbnail", "config": "{\"size\":256}"}]));
    assert_eq!(detail["proposal"]["id"], id);
    let more = srv.get_json("/api/location?path=more.png")["current"].clone();
    assert_eq!(more["thumbnail"]["blob"], more["blob"], "{more}");
    assert!(backfill().is_none());
}

#[test]
fn a_thumbnail_override_is_set_and_cleared_through_the_api() {
    if !have_magick() {
        return;
    }
    let s = scratch();
    picture(&s.root.join("video.png"));
    picture(&s.root.join("cover.png"));
    let mut f = std::fs::OpenOptions::new().append(true).open(s.root.join("cover.png")).unwrap();
    std::io::Write::write_all(&mut f, b"other content").unwrap();
    drop(f);
    let srv = Server::start(&s);
    verify(&srv, json!([{"name": "thumbnail"}]));
    let current = |path: &str| srv.get_json(&format!("/api/location?path={path}"))["current"].clone();
    let (x, y, text) = (current("video.png")["blob"].clone(), current("cover.png")["blob"].clone(), current("c.txt")["blob"].clone());
    let (x, y, text) = (x.as_str().unwrap(), y.as_str().unwrap(), text.as_str().unwrap());
    let route = |blob: &str| format!("/api/blobs/{blob}/thumbnail-override");
    let put = |blob: &str, body: Value| srv.authed("PUT", &route(blob)).json(&body).send();
    let history = || srv.get_json("/api/history").as_array().unwrap().clone();

    let r = put(x, json!({"blob": y}));
    assert_eq!((r.status, r.json()), (StatusCode::OK, json!({})), "{}", r.body);
    let shown = current("video.png")["thumbnail"].clone();
    assert_eq!((shown["blob"].as_str(), shown["override"].as_bool()), (Some(y), Some(true)), "{shown}");
    let image = srv.authed("GET", &format!("/api/blobs/{y}/artifacts/{}", shown["name"].as_str().unwrap())).send();
    assert_eq!(image.status, StatusCode::OK);
    assert_eq!(srv.get_json(&format!("/api/blobs/{x}"))["thumbnail_override"], y);
    let ops = history();
    assert_eq!(ops[0]["kind"], "set_thumbnail_override");
    assert_eq!(ops[0]["changes"], json!([{"entity": {"thumbnail_of": x}, "before": null, "after": y}]));
    // Again: nothing new.
    assert_eq!(put(x, json!({"blob": y})).status, StatusCode::OK);
    assert_eq!(history().len(), 1);

    // Refusals, each in the error shape.
    put(x, json!({"blob": x})).assert_error(StatusCode::BAD_REQUEST);
    put("blob_aaaaaaaaaaaaaaaaaaaaaaaaaa", json!({"blob": y})).assert_error(StatusCode::NOT_FOUND);
    put(x, json!({"blob": "blob_aaaaaaaaaaaaaaaaaaaaaaaaaa"})).assert_error(StatusCode::NOT_FOUND);
    let msg = put(x, json!({"blob": text})).assert_error(StatusCode::CONFLICT);
    assert!(msg.contains("choose another Blob"), "{msg}");
    put(x, json!({"from": y})).assert_error(StatusCode::BAD_REQUEST);
    srv.authed("DELETE", &route("blob_aaaaaaaaaaaaaaaaaaaaaaaaaa")).send().assert_error(StatusCode::NOT_FOUND);
    srv.request("PUT", &route(x)).json(&json!({"blob": y})).send().assert_error(StatusCode::UNAUTHORIZED);
    let r = srv.authed("GET", &route(x)).send();
    r.assert_error(StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(r.header("allow"), Some("PUT,DELETE"));
    assert_eq!(history().len(), 1, "refusals log nothing");

    let r = srv.authed("DELETE", &route(x)).send();
    assert_eq!((r.status, r.json()), (StatusCode::OK, json!({})), "{}", r.body);
    let shown = current("video.png")["thumbnail"].clone();
    assert_eq!((shown["blob"].as_str(), shown["override"].as_bool()), (Some(x), Some(false)), "{shown}");
    let ops = history();
    assert_eq!(ops[0]["kind"], "clear_thumbnail_override");
    assert_eq!(ops[0]["changes"], json!([{"entity": {"thumbnail_of": x}, "before": y, "after": null}]));
    assert_eq!(srv.authed("DELETE", &route(x)).send().status, StatusCode::OK);
    assert_eq!(history().len(), 2, "clearing again logs nothing");
}
