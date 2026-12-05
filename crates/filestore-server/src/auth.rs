//! The access token. Every `/api` request must present it, so neither a
//! page from another origin (DNS rebinding included) nor another local user
//! can use the API.
//!
//! `serve` keeps the token in `<catalog>/token` (mode 0600) and prints a URL
//! containing it. Opening `/?token=<token>` stores it in a cookie and
//! redirects to `/`; tools send `Authorization: Bearer <token>` instead.
//! Static files need no token.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use axum::Json;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;
use serde_json::json;

const FILE: &str = "token";
/// Random bytes in a token; it is their lowercase hex form.
const BYTES: usize = 32;

/// The token in `<catalog>/token`, created there first if the file does not
/// exist. Call only while holding the catalog lock.
pub fn load_or_create(catalog_dir: &Path) -> Result<String> {
    let path = catalog_dir.join(FILE);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let token = text.trim_end();
            if token.len() != 2 * BYTES || !token.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                bail!("{} does not hold a valid token; delete it to create a new one", path.display());
            }
            Ok(token.to_owned())
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let mut bytes = [0u8; BYTES];
            getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("reading system randomness: {e}"))?;
            let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            // Write a private temporary file and rename it, so the token
            // file is never readable by others and never half-written.
            let tmp = catalog_dir.join(format!("{FILE}.tmp"));
            match fs::remove_file(&tmp) {
                Err(e) if e.kind() != ErrorKind::NotFound => {
                    return Err(e).with_context(|| format!("removing {}", tmp.display()));
                }
                _ => {}
            }
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
                .with_context(|| format!("creating {}", tmp.display()))?;
            f.write_all(token.as_bytes())
                .and_then(|()| f.sync_all())
                .with_context(|| format!("writing {}", tmp.display()))?;
            fs::rename(&tmp, &path).with_context(|| format!("creating {}", path.display()))?;
            Ok(token)
        }
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub struct Auth {
    token: String,
    /// Cookies are per host, not per port: servers on other ports of the
    /// same host each need their own cookie name.
    cookie: String,
}

impl Auth {
    pub fn new(token: String, port: u16) -> Arc<Auth> {
        Arc::new(Auth {
            token,
            cookie: format!("filestore_token_{port}"),
        })
    }

    fn matches(&self, presented: &str) -> bool {
        constant_time_eq::constant_time_eq(presented.as_bytes(), self.token.as_bytes())
    }

    /// Whether the request carries the token, as a bearer token or cookie.
    fn accepts(&self, headers: &HeaderMap) -> bool {
        let bearer = headers.get_all(header::AUTHORIZATION).iter().any(|v| {
            v.to_str()
                .ok()
                .and_then(|v| v.split_once(' '))
                .is_some_and(|(scheme, token)| scheme.eq_ignore_ascii_case("bearer") && self.matches(token.trim()))
        });
        bearer
            || headers.get_all(header::COOKIE).iter().any(|v| {
                v.to_str().is_ok_and(|v| {
                    v.split(';')
                        .filter_map(|c| c.trim().split_once('='))
                        .any(|(name, value)| name == self.cookie && self.matches(value))
                })
            })
    }
}

#[derive(Deserialize)]
struct Login {
    token: Option<String>,
}

/// Middleware for the whole app: `/api` requires the token, and
/// `GET /?token=<token>` exchanges it for a cookie.
pub async fn guard(State(auth): State<Arc<Auth>>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    if path == "/api" || path.starts_with("/api/") {
        if !auth.accepts(req.headers()) {
            return unauthorized();
        }
    } else if path == "/"
        && req.method() == Method::GET
        && let Ok(Query(Login { token: Some(token) })) = Query::<Login>::try_from_uri(req.uri())
    {
        if !auth.matches(&token) {
            return (StatusCode::UNAUTHORIZED, "invalid token: open the URL that `filestore serve` printed\n")
                .into_response();
        }
        let cookie = format!("{}={}; HttpOnly; SameSite=Strict; Path=/", auth.cookie, auth.token);
        return ([(header::SET_COOKIE, cookie)], Redirect::to("/")).into_response();
    }
    next.run(req).await
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
        Json(json!({
            "error": "missing or invalid access token: open the URL that `filestore serve` printed, \
                      or send `Authorization: Bearer <token>` with the token from <catalog>/token"
        })),
    )
        .into_response()
}
