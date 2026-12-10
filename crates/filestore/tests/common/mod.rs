//! Shared fixtures for integration tests: a catalog and scan root under
//! the repository's `.local/test-tmp`.
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use filestore::Catalog;
use filestore::extract::ExtractorRequest;
use filestore::manifest::ManifestRequest;
use filestore::project;
use filestore::scan::{self, Hooks, NoHooks, Operation, RunOutcome, ScanRequest, Target, TargetKind};
use rusqlite::OptionalExtension;
use serde_json::json;

pub struct Env {
    pub _tmp: tempfile::TempDir,
    pub root: PathBuf,
    pub cat: Catalog,
}

pub fn env() -> Env {
    env_in(None)
}

/// An `env` whose catalog is always at `.local/test-tmp/<name>/catalog`,
/// made anew. `uv` keeps a converter's environment by the path of its
/// script, which is in the catalog: a test that runs a converter through
/// the real `uv` would otherwise leave a new environment in uv's cache on
/// every run.
pub fn env_named(name: &str) -> Env {
    env_in(Some(name))
}

fn env_in(name: Option<&str>) -> Env {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/test-tmp");
    fs::create_dir_all(&base).unwrap();
    let tmp = tempfile::Builder::new().prefix("it").tempdir_in(&base).unwrap();
    let root = tmp.path().join("files");
    fs::create_dir_all(&root).unwrap();
    let catdir = match name {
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
    Catalog::init(&catdir, &root).unwrap();
    let cat = Catalog::open(&catdir).unwrap();
    Env { _tmp: tmp, root, cat }
}

pub fn dir(path: &str, depth: Option<u32>) -> Target {
    Target { path: path.into(), kind: TargetKind::Dir, depth, compare_blob: None, manifests: Vec::new() }
}

pub fn file(path: &str) -> Target {
    Target { path: path.into(), kind: TargetKind::File, depth: None, compare_blob: None, manifests: Vec::new() }
}

/// A file target that names the Blob to compare the file with.
pub fn file_vs(path: &str, blob: &str) -> Target {
    Target { compare_blob: Some(blob.into()), ..file(path) }
}

/// A file target that asks for the file to be rendered as manifests.
pub fn file_as(path: &str, manifests: Vec<ManifestRequest>) -> Target {
    Target { manifests, ..file(path) }
}

/// A request for the built-in extractor `name` (`json`, `jsonl`).
pub fn builtin(name: &str) -> ManifestRequest {
    ManifestRequest { extractor: Some(name.into()), converter: None, version: None, config: json!({}) }
}

/// A request for converter `name` version `version` with `config`.
pub fn converter(name: &str, version: &str, config: serde_json::Value) -> ManifestRequest {
    ManifestRequest { extractor: None, converter: Some(name.into()), version: Some(version.into()), config }
}

impl Env {
    pub fn scan_with(&self, operation: Operation, targets: Vec<Target>, hooks: &dyn Hooks) -> RunOutcome {
        let r = scan::submit(&self.cat.conn, &ScanRequest { operation, targets, extractors: Vec::new(), bundle: None }, None).unwrap();
        scan::run(&self.cat, r.id, hooks).unwrap()
    }

    pub fn scan(&self, operation: Operation, targets: Vec<Target>) -> RunOutcome {
        self.scan_with(operation, targets, &NoHooks)
    }

    /// A Verify that also runs the named extractors.
    pub fn verify_extracting(&self, targets: Vec<Target>, extractors: Vec<ExtractorRequest>) -> RunOutcome {
        let req = ScanRequest { operation: Operation::Verify, targets, extractors, bundle: None };
        let r = scan::submit(&self.cat.conn, &req, None).unwrap();
        scan::run(&self.cat, r.id, &NoHooks).unwrap()
    }

    pub fn write(&self, rel: &str, data: &[u8]) {
        let p = self.root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }

    pub fn ino(&self, rel: &str) -> i64 {
        fs::symlink_metadata(self.root.join(rel)).unwrap().ino() as i64
    }

    /// (content, blob public id, verified at?, issue, check_result) of the
    /// current occurrence at `path`.
    pub fn state(&self, path: &str) -> Option<Occ> {
        self.cat
            .conn
            .query_row(
                "SELECT o.kind, o.content, b.public_id, o.verified_at IS NOT NULL, o.issue, o.check_result,
                        o.ino, o.listing_enum_id, o.listing_stale, o.size, o.ev_size, o.mtime_ns, o.ev_mtime_ns
                 FROM occurrences o JOIN locations l ON l.id = o.location_id
                 LEFT JOIN blobs b ON b.id = o.content_blob_id
                 WHERE l.path = ?1 AND o.ended_seq IS NULL
                   AND o.epoch_id = (SELECT max(id) FROM epochs)",
                [path.as_bytes()],
                |r| {
                    Ok(Occ {
                        kind: r.get(0)?,
                        content: r.get(1)?,
                        blob: r.get(2)?,
                        verified: r.get(3)?,
                        issue: r.get(4)?,
                        check: r.get(5)?,
                        ino: r.get(6)?,
                        listing: r.get(7)?,
                        listing_stale: r.get(8)?,
                        modified: r.get::<_, Option<i64>>(9)? != r.get::<_, Option<i64>>(10)?
                            || r.get::<_, Option<i64>>(11)? != r.get::<_, Option<i64>>(12)?,
                    })
                },
            )
            .optional()
            .unwrap()
    }

    pub fn ended(&self, path: &str) -> Vec<String> {
        let mut stmt = self
            .cat
            .conn
            .prepare(
                "SELECT o.end_reason FROM occurrences o JOIN locations l ON l.id = o.location_id
                 WHERE l.path = ?1 AND o.ended_seq IS NOT NULL ORDER BY o.id",
            )
            .unwrap();
        stmt.query_map([path.as_bytes()], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
    }

    pub fn count(&self, sql: &str) -> i64 {
        self.cat.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// The manifests of the Blob verified at `path`, as
    /// `(kind, name, version, config, records)`, by identity.
    pub fn manifests_at(&self, path: &str) -> Vec<(String, String, String, String, i64)> {
        let mut stmt = self
            .cat
            .conn
            .prepare(
                "SELECT m.kind, m.name, m.version, m.config, m.record_count FROM manifests m
                 JOIN occurrences o ON o.verified_blob_id = m.blob_id JOIN locations l ON l.id = o.location_id
                 WHERE l.path = ?1 AND o.ended_seq IS NULL AND o.epoch_id = (SELECT max(id) FROM epochs)
                 ORDER BY m.kind, m.name, m.version, m.config",
            )
            .unwrap();
        stmt.query_map([path.as_bytes()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    /// The records, as minified JSON text, of the manifest of the Blob
    /// verified at `path` rendered by `name` of `kind`.
    pub fn records_at(&self, path: &str, kind: &str, name: &str) -> Vec<String> {
        let mut stmt = self
            .cat
            .conn
            .prepare(
                "SELECT json(r.data) FROM manifest_records r JOIN manifests m ON m.id = r.manifest_id
                 JOIN occurrences o ON o.verified_blob_id = m.blob_id JOIN locations l ON l.id = o.location_id
                 WHERE l.path = ?1 AND o.ended_seq IS NULL AND m.kind = ?2 AND m.name = ?3
                   AND o.epoch_id = (SELECT max(id) FROM epochs)
                 ORDER BY r.ordinal",
            )
            .unwrap();
        stmt.query_map(rusqlite::params![path.as_bytes(), kind, name], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
    }

    /// `(severity, code, message)` of the diagnostics of scan `scan`.
    pub fn diagnostics(&self, scan: i64) -> Vec<(String, String, String)> {
        let mut stmt = self
            .cat
            .conn
            .prepare("SELECT severity, code, message FROM diagnostics WHERE scan_id = ?1 ORDER BY id")
            .unwrap();
        stmt.query_map([scan], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect()
    }

    /// A Verify of `targets`; the scan is published.
    pub fn verify(&self, targets: Vec<Target>) -> RunOutcome {
        let out = self.scan(Operation::Verify, targets);
        assert!(out.publication_seq.is_some(), "{out:?}");
        out
    }

    pub fn assert_rebuild_matches(&self) {
        let before = project::snapshot(&self.cat.conn).unwrap();
        project::rebuild(&self.cat.conn).unwrap();
        let after = project::snapshot(&self.cat.conn).unwrap();
        assert_eq!(before, after, "rebuilt projection differs from the incremental one");
    }
}

#[derive(Debug)]
#[allow(dead_code)]
pub struct Occ {
    pub kind: Option<String>,
    pub content: String,
    pub blob: Option<String>,
    pub verified: bool,
    pub issue: Option<String>,
    pub check: Option<String>,
    pub ino: Option<i64>,
    pub listing: Option<i64>,
    pub listing_stale: i64,
    pub modified: bool,
}

pub fn big(seed: u8, len: usize) -> Vec<u8> {
    let mut x: u32 = 0x9e37_79b9 ^ u32::from(seed);
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

// ----- the thumbnail extractor, with scripts standing in for its tools ------

/// The start of a PNG of the given size: enough for the extractor's checks.
pub fn png(width: u32, height: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    b.extend(width.to_be_bytes());
    b.extend(height.to_be_bytes());
    b.extend([8, 2, 0, 0, 0, 0, 0, 0, 0]);
    b.extend(b"\x00\x00\x00\x00IEND\xaeB`\x82");
    b
}

/// A file that `sniff` takes for a PNG image, different for each seed.
pub fn image(seed: u8) -> Vec<u8> {
    let mut b = png(640, 480);
    b.extend(big(seed, 4096));
    b
}

/// The thumbnail extractor with its default settings, for a Verify request.
pub fn thumbnail() -> Vec<ExtractorRequest> {
    vec![ExtractorRequest { name: "thumbnail".into(), config: json!({}) }]
}

/// Install shell scripts as the thumbnail extractor's tools. Each answers a
/// version query; otherwise `magick` runs `magick_body` and the others fail.
/// Returns the directory that holds them, for the files a test shares with
/// its scripts.
pub fn fake_tools(e: &mut Env, magick_body: &str) -> PathBuf {
    fake_tool_set(e, &[("magick", magick_body)])
}

/// `fake_tools` with a body for each named tool; the others fail.
pub fn fake_tool_set(e: &mut Env, bodies: &[(&str, &str)]) -> PathBuf {
    fake_tools_in(e, "tools", "fake-1", bodies)
}

/// `fake_tool_set` in the directory `name` of the test's scratch directory,
/// with each tool reporting `version`: another build of the tools.
pub fn fake_tools_in(e: &mut Env, name: &str, version: &str, bodies: &[(&str, &str)]) -> PathBuf {
    let tools = e._tmp.path().join(name);
    fs::create_dir_all(&tools).unwrap();
    for name in ["magick", "pdftoppm", "ffmpeg", "ffprobe"] {
        let body = bodies.iter().find(|(n, _)| *n == name).map_or("exit 1", |(_, b)| b);
        let path = tools.join(name);
        // A version query is the only argument: `ffprobe -v error …` is not one.
        let script = format!("#!/bin/sh\ncase \"$*\" in -version|-v) echo '{name} version {version}'; exit 0;; esac\n{body}\n");
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let x = &mut e.cat.extraction;
    (x.magick, x.pdftoppm, x.ffmpeg, x.ffprobe) =
        (tools.join("magick"), tools.join("pdftoppm"), tools.join("ffmpeg"), tools.join("ffprobe"));
    tools
}

// ----- converters, with a script standing in for `uv` -----------------------

/// Install shell scripts as `uv` and as the interpreter it names. `uv`
/// appends each command line it gets to `uv.log` in its directory. `uv
/// sync` succeeds, after sleeping for the seconds in `sync.sleep` if that
/// file exists. `uv python find --script <file>` names the interpreter of
/// a stand-in environment for the script, `env-<file name>/bin/python`
/// beside a `pyvenv.cfg` with the script's file name as its `prompt`, as
/// uv makes one, or prints what `find.out` holds if that file exists. The
/// interpreter writes its arguments, one per line, to `python.args`, and
/// its environment variables and working directory to `python.env`, and
/// runs the converter's script (its first argument) with `sh`, passing it
/// the rest: converters registered in these tests are shell scripts.
/// Returns the directory that holds them all.
pub fn fake_uv(e: &mut Env) -> PathBuf {
    let dir = e._tmp.path().join("uv");
    fs::create_dir_all(&dir).unwrap();
    let python = dir.join("python");
    let uv = dir.join("uv");
    let d = dir.display();
    let scripts = [
        (
            &python,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{d}/python.args'\n\
                 {{ echo \"VIRTUAL_ENV=$VIRTUAL_ENV\"; echo \"PATH0=${{PATH%%:*}}\"; echo \"PYTHONHASHSEED=$PYTHONHASHSEED\"; \
                 echo \"PYTHONUTF8=$PYTHONUTF8\"; echo \"PYTHONSAFEPATH=$PYTHONSAFEPATH\"; echo \"PWD=$(pwd)\"; }} > '{d}/python.env'\n\
                 exec sh \"$@\"\n"
            ),
        ),
        (
            &uv,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{d}/uv.log'\n\
                 case \"$1\" in\n\
                 sync) [ -f '{d}/sync.sleep' ] && sleep \"$(cat '{d}/sync.sleep')\"; exit 0;;\n\
                 python) if [ -f '{d}/find.out' ]; then cat '{d}/find.out'; exit 0; fi\n\
                   for a; do script=$a; done\n\
                   env='{d}'/env-$(basename \"$script\")\n\
                   mkdir -p \"$env/bin\"\n\
                   printf 'home = /usr/bin\\nuv = fake\\nprompt = %s\\n' \"$(basename \"$script\")\" > \"$env/pyvenv.cfg\"\n\
                   cp '{d}/python' \"$env/bin/python\"\n\
                   echo \"$env/bin/python\"; exit 0;;\n\
                 esac\nexit 2\n"
            ),
        ),
    ];
    for (path, script) in scripts {
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    e.cat.extraction.uv = uv;
    dir
}
