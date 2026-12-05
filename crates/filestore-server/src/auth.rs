//! The access token. Every `/api` request must present it as
//! `Authorization: Bearer <token>`, so neither a page from another origin
//! (DNS rebinding and pages on other local ports included) nor another
//! local user can use the API without reading the token.
//!
//! `serve` keeps the token in `<catalog>/token` (mode 0600) and prints
//! `http://<listen>/#token=<token>`; the web UI takes it from the fragment.
//! No cookie is used: a browser would send it by itself, to every port of
//! the host. Static files need no token.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::api::ApiError;

const FILE: &str = "token";
/// Random bytes in a token; it is their lowercase hex form.
const BYTES: usize = 32;

/// The token in `<catalog>/token`, created there first if the file does not
/// exist. Call only while holding the catalog lock.
///
/// An existing file that is a symlink, is not a regular file, or grants
/// any access to group or others is refused, not repaired: others may
/// already have read it.
pub fn load_or_create(catalog_dir: &Path) -> Result<String> {
    let path = catalog_dir.join(FILE);
    // The checks apply to the opened file, so nothing can be swapped in
    // between check and read. O_NONBLOCK: opening a FIFO must not hang.
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path);
    match opened {
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            bail!("{} is a symbolic link; delete it to create a new token", path.display());
        }
        Ok(mut file) => {
            let p = path.display();
            let meta = file.metadata().with_context(|| format!("examining {p}"))?;
            if !meta.is_file() {
                bail!("{p} is not a regular file; delete it to create a new token");
            }
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                bail!(
                    "{p} is accessible to other users (mode {mode:03o}), who may have read the token; \
                     delete it to create a new one"
                );
            }
            let mut text = String::new();
            file.read_to_string(&mut text).with_context(|| format!("reading {p}"))?;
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
        Err(e) => Err(e).with_context(|| format!("opening {}", path.display())),
    }
}

pub struct Auth {
    token: String,
}

impl Auth {
    pub fn new(token: String) -> Arc<Auth> {
        Arc::new(Auth { token })
    }

    /// Whether the request carries `Authorization: Bearer <token>`.
    fn accepts(&self, headers: &HeaderMap) -> bool {
        headers.get_all(header::AUTHORIZATION).iter().any(|v| {
            v.to_str().ok().and_then(|v| v.split_once(' ')).is_some_and(|(scheme, token)| {
                scheme.eq_ignore_ascii_case("bearer")
                    && constant_time_eq::constant_time_eq(token.trim().as_bytes(), self.token.as_bytes())
            })
        })
    }
}

/// Middleware for the whole app: every `/api` request needs the token.
pub async fn guard(State(auth): State<Arc<Auth>>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    if (path == "/api" || path.starts_with("/api/")) && !auth.accepts(req.headers()) {
        return unauthorized();
    }
    next.run(req).await
}

fn unauthorized() -> Response {
    let e = ApiError::new(
        StatusCode::UNAUTHORIZED,
        "missing or invalid access token: open the URL that `filestore serve` printed, \
         or send `Authorization: Bearer <token>` with the token from <catalog>/token",
    );
    ([(header::WWW_AUTHENTICATE, "Bearer")], e).into_response()
}
