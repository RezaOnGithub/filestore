//! Starts the real `filestore` binary on an ephemeral port, against a
//! catalog and root under the repository's `.local/test-tmp`, and talks to
//! it over HTTP.
#![allow(dead_code)]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use std::{fs, thread};

use serde_json::Value;
use ureq::http::{HeaderMap, StatusCode};

/// A scratch catalog directory and scan root.
pub struct Scratch {
    _tmp: tempfile::TempDir,
    pub root: PathBuf,
    pub catalog: PathBuf,
}

pub fn scratch() -> Scratch {
    scratch_in(None)
}

/// A `scratch` whose catalog is always at `.local/test-tmp/<name>/catalog`,
/// made anew: `uv` keeps a converter's environment by the path of its
/// script, which is in the catalog, so a test that runs a converter
/// through the real `uv` would otherwise leave a new environment in uv's
/// cache on every run.
pub fn scratch_named(name: &str) -> Scratch {
    scratch_in(Some(name))
}

fn scratch_in(name: Option<&str>) -> Scratch {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/test-tmp");
    fs::create_dir_all(&base).unwrap();
    let tmp = tempfile::Builder::new().prefix("srv").tempdir_in(&base).unwrap();
    let root = tmp.path().join("files");
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("docs/a.txt"), b"alpha\n").unwrap();
    fs::write(root.join("docs/b.txt"), b"bravo\n").unwrap();
    fs::write(root.join("c.txt"), b"charlie\n").unwrap();
    let catalog = match name {
        None => tmp.path().join("catalog"),
        Some(name) => {
            let fixed = base.join(name);
            if fixed.exists() {
                fs::remove_dir_all(&fixed).unwrap();
            }
            fs::create_dir_all(&fixed).unwrap();
            fixed.join("catalog")
        }
    };
    Scratch { _tmp: tmp, root, catalog }
}

/// Run a `filestore` subcommand to completion.
pub fn cli(args: &[&str]) -> std::process::Output {
    let out = Command::new(env!("CARGO_BIN_EXE_filestore")).args(args).output().unwrap();
    assert!(out.status.success(), "filestore {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    out
}

/// A running `filestore serve`. Dropping it kills the process by its PID.
pub struct Server {
    child: Child,
    pub base: String,
    pub port: u16,
    /// The token from the URL the server printed.
    pub token: String,
    agent: ureq::Agent,
}

impl Server {
    /// Start a server for `s`, creating the catalog on first use.
    pub fn start(s: &Scratch) -> Server {
        Server::start_with(s, &[])
    }

    /// `start` with more arguments for `serve`.
    pub fn start_with(s: &Scratch, args: &[&std::ffi::OsStr]) -> Server {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_filestore"));
        cmd.arg("serve").arg("--catalog").arg(&s.catalog).args(["--listen", "127.0.0.1:0"]).args(args);
        if !s.catalog.exists() {
            cmd.arg("--root").arg(&s.root);
        }
        let mut child = cmd.stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel();
        // Keep draining stderr so the server never blocks on it.
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                let _ = tx.send(line);
            }
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut log = String::new();
        let url = loop {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(line) => {
                    log.push_str(&line);
                    log.push('\n');
                    if line.contains("/#token=")
                        && let Some(i) = line.find("http://")
                    {
                        break line[i..].trim().to_owned();
                    }
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("the server printed no token URL:\n{log}");
                }
            }
        };
        let (base, token) = url.split_once("/#token=").unwrap();
        let port = base.rsplit(':').next().unwrap().parse().unwrap();
        // A fresh connection per request: after an early answer, such as a
        // 401 before the body was read, the server may close a connection
        // that a pool would hand to the next request.
        let agent = ureq::Agent::config_builder()
            .max_idle_connections(0)
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .into();
        Server {
            child,
            base: base.to_owned(),
            port,
            token: token.to_owned(),
            agent,
        }
    }

    /// A request to `path` with no credentials.
    pub fn request(&self, method: &str, path: &str) -> Req<'_> {
        Req {
            server: self,
            method: method.to_owned(),
            path: path.to_owned(),
            headers: Vec::new(),
            body: None,
        }
    }

    /// A request to `path` with the bearer token.
    pub fn authed(&self, method: &str, path: &str) -> Req<'_> {
        self.request(method, path).header("authorization", &format!("Bearer {}", self.token))
    }

    /// GET `path` with the bearer token; the response must be 200.
    pub fn get_json(&self, path: &str) -> Value {
        let r = self.authed("GET", path).send();
        assert_eq!(r.status, StatusCode::OK, "GET {path}: {}", r.body);
        r.json()
    }

    /// Wait until no scan runs or waits.
    pub fn wait_idle(&self) -> Value {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let s = self.get_json("/api/status");
            if s["busy"].is_null() && s["queued"].as_array().is_some_and(|q| q.is_empty()) {
                return s;
            }
            assert!(Instant::now() < deadline, "scans did not finish: {s}");
            thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn stop(mut self) {
        self.kill();
    }

    /// The server's process ID.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Ask the server to stop, as Ctrl-C or a service manager does
    /// (SIGTERM), and wait up to `within` for it to exit. Returns how long
    /// it took, or `None` if it was still running (it is then killed).
    pub fn terminate(mut self, within: Duration) -> Option<Duration> {
        let started = Instant::now();
        // SAFETY: a plain system call on the server's own process ID, which
        // stays ours until it is reaped below.
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        while started.elapsed() < within {
            if let Ok(Some(_)) = self.child.try_wait() {
                return Some(started.elapsed());
            }
            thread::sleep(Duration::from_millis(20));
        }
        self.kill();
        None
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.kill();
    }
}

pub struct Req<'a> {
    server: &'a Server,
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
}

impl Req<'_> {
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    /// A raw body, sent with no content type unless one is set.
    pub fn body(mut self, body: &str) -> Self {
        self.body = Some(body.to_owned());
        self
    }

    /// A JSON body with `content-type: application/json`.
    pub fn json(self, body: &Value) -> Self {
        self.header("content-type", "application/json").body(&body.to_string())
    }

    pub fn send(self) -> Resp {
        let mut b = ureq::http::Request::builder()
            .method(self.method.as_str())
            .uri(format!("{}{}", self.server.base, self.path));
        for (k, v) in &self.headers {
            b = b.header(k, v);
        }
        let mut res = match self.body {
            Some(body) => self.server.agent.run(b.body(body).unwrap()),
            None => self.server.agent.run(b.body(()).unwrap()),
        }
        .unwrap_or_else(|e| panic!("{} {}: {e}", self.method, self.path));
        let bytes = res.body_mut().read_to_vec().unwrap();
        Resp {
            status: res.status(),
            headers: res.headers().clone(),
            body: String::from_utf8_lossy(&bytes).into_owned(),
            bytes,
        }
    }
}

#[derive(Debug)]
pub struct Resp {
    pub status: StatusCode,
    pub headers: HeaderMap,
    /// The body as text, with any invalid UTF-8 replaced.
    pub body: String,
    pub bytes: Vec<u8>,
}

impl Resp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|v| v.to_str().unwrap())
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }

    /// Assert the error shape: `{"error": "<message>"}` as
    /// `application/json`, with `status`. Returns the message.
    pub fn assert_error(&self, status: StatusCode) -> String {
        assert_eq!(self.status, status, "body: {}", self.body);
        assert_eq!(self.header("content-type"), Some("application/json"), "{self:?}");
        let v = self.json();
        let obj = v.as_object().unwrap_or_else(|| panic!("not an object: {v}"));
        assert_eq!(obj.len(), 1, "{v}");
        let msg = obj["error"].as_str().unwrap_or_else(|| panic!("no error message: {v}"));
        assert!(!msg.is_empty());
        msg.to_owned()
    }
}
