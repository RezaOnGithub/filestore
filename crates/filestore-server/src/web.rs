//! The web UI. A release build embeds `web/dist`; a debug build reads it
//! from the source tree at run time; `--web DIR` serves another directory.
//! Paths that name no file get `index.html`, so the UI loads at any path.

use std::path::PathBuf;

use axum::Router;
use axum::http::{Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;
use tower_http::services::{ServeDir, ServeFile};

/// `allow_missing` lets debug builds, tests, and clippy run without a built
/// UI. A release build refuses to start without one (see `build.rs`).
#[derive(RustEmbed)]
#[folder = "../../web/dist"]
#[allow_missing = true]
struct Dist;

const NOT_BUILT: &str = "the web UI is not built (run `npm run build` in web/)";

/// A router whose fallback serves the UI, from `dir` if given.
pub fn router(dir: Option<PathBuf>) -> Router {
    match dir {
        Some(dir) => {
            let index = dir.join("index.html");
            if !index.exists() {
                eprintln!("warning: no web UI at {}; serving the API only", dir.display());
            }
            Router::new().fallback_service(ServeDir::new(&dir).fallback(ServeFile::new(index)))
        }
        None => {
            if Dist::get("index.html").is_none() {
                eprintln!("warning: {NOT_BUILT}; serving the API only");
            }
            Router::new().fallback(embedded)
        }
    }
}

async fn embedded(method: Method, uri: Uri) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET, HEAD")]).into_response();
    }
    let path = uri.path().trim_start_matches('/');
    let Some(file) = Dist::get(path).or_else(|| Dist::get("index.html")) else {
        return (StatusCode::NOT_FOUND, format!("{NOT_BUILT}\n")).into_response();
    };
    let mime = file.metadata.mimetype().to_owned();
    ([(header::CONTENT_TYPE, mime)], file.data).into_response()
}
