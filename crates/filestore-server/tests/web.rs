//! Serving the web UI from a directory with `--web DIR`, instead of the
//! copy a release build embeds.

mod common;

use std::fs;

use common::{Server, scratch};
use ureq::http::StatusCode;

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
        let t = r.header("content-type").unwrap_or_default();
        assert!(t.starts_with(content_type), "{path}: {t}");
        assert_eq!(r.body, body, "{path}");
    }

    // The API is not part of the UI: it still needs the token.
    srv.request("GET", "/api/status").send().assert_error(StatusCode::UNAUTHORIZED);
    assert_eq!(srv.authed("GET", "/api/status").send().status, StatusCode::OK);
    srv.authed("GET", "/api/no-such-route").send().assert_error(StatusCode::NOT_FOUND);
}
