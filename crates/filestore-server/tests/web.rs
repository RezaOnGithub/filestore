//! Serving the web UI from a directory with `--web DIR`, instead of the
//! copy a release build embeds.

mod common;

use std::fs;

use common::{Resp, Server, scratch};
use ureq::http::StatusCode;

/// No page may frame the UI.
fn assert_no_framing(r: &Resp, path: &str) {
    assert_eq!(r.header("content-security-policy"), Some("frame-ancestors 'none'"), "{path}");
    assert_eq!(r.header("x-frame-options"), Some("DENY"), "{path}");
}

#[test]
fn a_web_dir_serves_its_files_and_falls_back_to_index_html() {
    let s = scratch();
    let web = s.catalog.with_file_name("web");
    fs::create_dir_all(web.join("assets")).unwrap();
    let index = "<!doctype html><title>scratch UI</title>";
    fs::write(web.join("index.html"), index).unwrap();
    fs::write(web.join("assets/app.js"), "console.log(1);").unwrap();
    fs::write(web.join("assets/app.css"), "body { margin: 0 }").unwrap();
    let srv = Server::start_with(&s, &["--web".as_ref(), web.as_os_str()]);

    for (path, content_type, body) in [
        ("/", "text/html", index),
        ("/assets/app.js", "text/javascript", "console.log(1);"),
        ("/assets/app.css", "text/css", "body { margin: 0 }"),
        // Paths that name no file get index.html: the UI keeps its state
        // in the fragment, but any link into it still loads.
        ("/some/deep/link", "text/html", index),
        ("/assets/missing.js", "text/html", index),
    ] {
        let r = srv.request("GET", path).send();
        assert_eq!(r.status, StatusCode::OK, "{path}");
        assert_no_framing(&r, path);
        let t = r.header("content-type").unwrap_or_default();
        assert!(t.starts_with(content_type), "{path}: {t}");
        assert_eq!(r.body, body, "{path}");
    }

    // The API is not part of the UI: it still needs the token.
    srv.request("GET", "/api/status").send().assert_error(StatusCode::UNAUTHORIZED);
    assert_eq!(srv.authed("GET", "/api/status").send().status, StatusCode::OK);
    srv.authed("GET", "/api/no-such-route").send().assert_error(StatusCode::NOT_FOUND);
}

#[test]
fn the_built_in_ui_cannot_be_framed() {
    // A debug build reads web/dist at run time: these are the UI's files
    // when it is built, or "not built" answers when it is not. Either way
    // they carry the headers.
    let s = scratch();
    let srv = Server::start(&s);
    let mut paths = vec!["/".to_owned(), "/index.html".into(), "/assets/app.js".into(), "/some/deep/link".into()];
    // A real asset too, when the UI is built.
    let index = srv.request("GET", "/").send().body;
    if let Some(i) = index.find("/assets/") {
        let end = index[i..].find('"').unwrap();
        paths.push(index[i..i + end].to_owned());
    }
    for path in &paths {
        let r = srv.request("GET", path).send();
        assert!(matches!(r.status, StatusCode::OK | StatusCode::NOT_FOUND), "{path}: {r:?}");
        assert_no_framing(&r, path);
    }
}
