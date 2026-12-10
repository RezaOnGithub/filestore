//! Converters (DESIGN.md §12.1, OPEN_QUESTIONS.md Q17): Python scripts with
//! PEP 723 inline metadata that render a file in a format Filestore does
//! not know as manifest records. A converter is registered by a semantic
//! operation that stores its text under a name and version, unique as a
//! pair and immutable: a changed script is a new version, and Filestore
//! runs the stored text, so every manifest leads to the exact script that
//! rendered it. Registration runs nothing.
//!
//! Converters have a namespace of their own: a converter called `json` is
//! not the built-in extractor, and a request names a converter as one.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::json;

use crate::extract::{SeekError, Settings};
use crate::ids::now_ms;
use crate::manifest::{self, Rendered};
use crate::tool::{self, ToolError};
use crate::{Error, Result, semantic};

/// The largest script a converter may have.
pub const MAX_SCRIPT: usize = 1 << 20;
/// The longest name or version.
const MAX_LABEL: usize = 64;

/// Check a converter's name or version: 1 to 64 lowercase ASCII letters,
/// digits, `.`, `_`, and `-`, starting with a letter or digit. Both appear
/// in routes, file names, and command lines as they are.
pub fn check_label(s: &str, what: &str) -> Result<()> {
    let ok = !s.is_empty()
        && s.len() <= MAX_LABEL
        && s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "a converter's {what} is 1 to {MAX_LABEL} lowercase letters, digits, `.`, `_`, and `-`, \
             starting with a letter or digit, not {s:?}"
        )))
    }
}

/// Check that `text` has exactly one PEP 723 `script` block, found as
/// PEP 723's reference regular expression finds blocks: a line
/// `# /// <type>`, one or more comment lines (`#`, or `# ` and text), and
/// a closing line `# ///`, the last one before the comment lines end.
/// The error says what is wrong. This reads text only; nothing runs.
pub fn check_metadata(text: &str) -> std::result::Result<(), String> {
    let lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    let comment = |l: &str| l == "#" || l.starts_with("# ");
    let (mut scripts, mut others, mut unclosed) = (0, Vec::new(), false);
    let mut i = 0;
    while i < lines.len() {
        let kind = lines[i]
            .strip_prefix("# /// ")
            .filter(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
        if let Some(kind) = kind {
            let mut close = None;
            let mut j = i + 1;
            while j < lines.len() && comment(lines[j]) {
                if lines[j] == "# ///" && j > i + 1 {
                    close = Some(j);
                }
                j += 1;
            }
            match close {
                Some(end) => {
                    if kind == "script" {
                        scripts += 1;
                    } else {
                        others.push(kind);
                    }
                    i = end + 1;
                    continue;
                }
                None if kind == "script" => unclosed = true,
                None => {}
            }
        }
        i += 1;
    }
    match scripts {
        1 => Ok(()),
        0 if unclosed => Err("its `# /// script` line is not followed by comment lines and a closing `# ///`".into()),
        0 if !others.is_empty() => Err(format!("it has a `# /// {}` block, but no `# /// script` one", others[0])),
        0 => Err("it has no `# /// script` block".into()),
        n => Err(format!("it has {n} `# /// script` blocks; PEP 723 allows one")),
    }
}

/// What registering did: the operation, or none when the converter was
/// registered with this text already.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Registered {
    pub name: String,
    pub version: String,
    pub op: Option<String>,
}

/// Register `script` as converter `name` version `version`. The same text
/// again changes nothing and logs nothing; other text under a registered
/// name and version is a conflict.
pub fn register(conn: &Connection, name: &str, version: &str, script: &str) -> Result<Registered> {
    check_label(name, "name")?;
    check_label(version, "version")?;
    if script.trim().is_empty() {
        return Err(Error::Invalid("the converter's script is empty".into()));
    }
    if script.len() > MAX_SCRIPT {
        return Err(Error::Invalid(format!(
            "the converter's script has {} bytes; at most {MAX_SCRIPT} are taken",
            script.len()
        )));
    }
    check_metadata(script).map_err(|why| {
        Error::Invalid(format!(
            "the converter's script needs a PEP 723 `# /// script` block, which declares its Python version \
             and dependencies for uv: {why}"
        ))
    })?;
    let tx = crate::catalog::atomic(conn)?;
    let existing: Option<String> = tx
        .query_row(
            "SELECT script FROM converters WHERE name = ?1 AND version = ?2",
            params![name, version],
            |r| r.get(0),
        )
        .optional()?;
    let done = |op| Registered {
        name: name.into(),
        version: version.into(),
        op,
    };
    match existing {
        Some(text) if text == script => return Ok(done(None)),
        Some(_) => {
            return Err(Error::Conflict(format!(
                "converter {name} version {version} is registered with another script; \
                 a changed script is a new version"
            )));
        }
        None => {}
    }
    let lines = script.lines().count();
    let summary = format!("Registered converter {name} version {version} ({} bytes)", script.len());
    let changes = json!([{
        "entity": {"converter": name, "version": version},
        "before": null,
        "after": {"bytes": script.len(), "lines": lines},
    }]);
    let (op_row, op) = semantic::record_op_row(&tx, "register_converter", &summary, changes, None)?;
    tx.execute(
        "INSERT INTO converters (name, version, script, semantic_op_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![name, version, script, op_row, now_ms()],
    )?;
    tx.commit()?;
    Ok(done(Some(op)))
}

/// A registered converter, as listed.
#[derive(Serialize, Clone, Debug)]
pub struct ConverterView {
    pub name: String,
    pub version: String,
    pub created_at: i64,
    /// The `register_converter` operation.
    pub op: String,
    /// Size of the script, in bytes.
    pub bytes: i64,
    /// Manifests it has rendered.
    pub manifests: i64,
}

/// A converter with its script.
#[derive(Serialize, Clone, Debug)]
pub struct ConverterDetail {
    #[serde(flatten)]
    pub converter: ConverterView,
    pub script: String,
}

const COLUMNS: &str = "c.name, c.version, c.created_at, o.public_id, length(CAST(c.script AS BLOB)),
        (SELECT count(*) FROM manifests m WHERE m.converter_id = c.id)";
const FROM: &str = "FROM converters c JOIN semantic_ops o ON o.id = c.semantic_op_id";

fn view(r: &rusqlite::Row) -> rusqlite::Result<ConverterView> {
    Ok(ConverterView {
        name: r.get(0)?,
        version: r.get(1)?,
        created_at: r.get(2)?,
        op: r.get(3)?,
        bytes: r.get(4)?,
        manifests: r.get(5)?,
    })
}

/// Every registered converter, by name and then version (bytewise).
pub fn list(conn: &Connection) -> Result<Vec<ConverterView>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} {FROM} ORDER BY c.name, c.version"))?;
    let rows = stmt.query_map([], view)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Converter `name` version `version`, with its script.
pub fn detail(conn: &Connection, name: &str, version: &str) -> Result<ConverterDetail> {
    let sql = format!("SELECT {COLUMNS}, c.script {FROM} WHERE c.name = ?1 AND c.version = ?2");
    conn.query_row(&sql, params![name, version], |r| {
        Ok(ConverterDetail {
            converter: view(r)?,
            script: r.get(6)?,
        })
    })
    .optional()?
    .ok_or_else(|| Error::NotFound(format!("converter {name} version {version}")))
}

// ----- running ---------------------------------------------------------------

/// The directory under the catalog that holds the scripts `uv` runs.
pub const SCRIPT_DIR: &str = "converters";
/// How much of a failed run's standard error a diagnostic keeps.
const STDERR_KEPT: usize = 1000;

/// The script of converter row `id`.
pub(crate) fn script(conn: &Connection, id: i64) -> Result<String> {
    Ok(conn.query_row("SELECT script FROM converters WHERE id = ?1", [id], |r| r.get(0))?)
}

/// Write `text` to the converter's file in the catalog,
/// `converters/<name>/<version>/<name>.py`, unless it holds it already.
/// The path stays the same for a name and version, because `uv` keeps a
/// script's environment by its path: the next run finds it. A directory
/// per name and per version keeps two converters from sharing a file (and
/// so an environment): labels hold no `/`, and none is `.` or `..`.
fn script_file(catalog: &Path, name: &str, version: &str, text: &str) -> io::Result<PathBuf> {
    let dir = catalog.join(SCRIPT_DIR).join(name).join(version);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{name}.py"));
    if std::fs::read(&path).ok().as_deref() != Some(text.as_bytes()) {
        let tmp = dir.join(format!(".{name}.py.tmp"));
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(path)
}

/// The end of what a program wrote to standard error, for a diagnostic.
fn stderr_tail(stderr: &str) -> String {
    let text = stderr.trim();
    if text.len() <= STDERR_KEPT {
        return text.to_string();
    }
    let mut cut = text.len() - STDERR_KEPT;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    format!("…{}", &text[cut..])
}

/// What a step of a converter's run wrote to standard output, or why it
/// failed, naming the step.
fn step(r: std::result::Result<tool::Finished, ToolError>, what: &str) -> std::result::Result<Vec<u8>, SeekError> {
    match r {
        Ok(f) if f.status.success() => Ok(f.stdout),
        Ok(f) => {
            let how = match f.status.code() {
                Some(c) => format!("exit status {c}"),
                None => f.failure(),
            };
            let tail = stderr_tail(&f.stderr);
            Err(SeekError::Failed(if tail.is_empty() {
                format!("{what}: {how}")
            } else {
                format!("{what}: {how}; standard error: {tail}")
            }))
        }
        Err(ToolError::Missing) if what.starts_with("uv") => Err(SeekError::Missing("uv".into())),
        Err(ToolError::Missing) => Err(SeekError::Failed(format!("{what} does not exist"))),
        Err(ToolError::Timeout) => Err(SeekError::Timeout(what.into())),
        Err(ToolError::Cancelled) => Err(SeekError::Cancelled(what.into())),
        Err(ToolError::Failed(m)) => Err(SeekError::Failed(format!("{what}: {m}"))),
    }
}

/// The environment `uv sync` prepared for the script at `script`, if
/// interpreter `python` is in it: `<env>/bin/python`, beside a
/// `<env>/pyvenv.cfg` whose `prompt` is the script's file name, which uv
/// writes into a script's environment. Anything else would run the script
/// without the dependencies it declares: `uv python find --script` names a
/// base interpreter when the script's environment does not exist (as
/// under `UV_NO_CACHE`, where `uv sync` builds it in a cache it then
/// deletes), and an active virtual environment's when one is set.
fn script_environment<'a>(python: &'a Path, script: &Path) -> Option<&'a Path> {
    let env = python.parent()?.parent()?;
    let cfg = std::fs::read_to_string(env.join("pyvenv.cfg")).ok()?;
    let file = script.file_name()?.to_str()?;
    cfg.lines()
        .any(|l| l.split_once('=').is_some_and(|(k, v)| k.trim() == "prompt" && v.trim() == file))
        .then_some(env)
}

/// Run converter `name` `version`, whose stored text is `text`, on the open
/// file with its canonical configuration `config`, and render what it
/// prints as JSON Lines. The text is written to a file in the catalog
/// (`script_file`), and three programs run through `tool::run`, under one
/// deadline (`Settings::converter_deadline`) that covers them all:
///
/// 1. `uv sync --no-config --quiet --script <file>` makes or updates the
///    script's environment from its inline metadata, installing its
///    dependencies on first use;
/// 2. `uv python find --no-config --script <file>` names the
///    environment's interpreter;
/// 3. that interpreter runs the file, with `config` as its only argument
///    and the managed file as its descriptor 3, never a path.
///
/// The converter is thus a direct child, not a grandchild under `uv run`:
/// the death signal, the deadline, the process-group kill, and a
/// cancellation of the scan (`cancelled`) reach Python itself. `--no-config` keeps `uv` from reading `pyproject.toml`,
/// `uv.toml`, or `.python-version` files, the user's included; the
/// working directory is the scratch directory `tool::run` gives each
/// program, under the catalog, never in the managed tree.
#[allow(clippy::too_many_arguments)]
pub fn run(
    conn: &Connection,
    settings: &Settings,
    catalog: &Path,
    name: &str,
    version: &str,
    text: &str,
    config: &str,
    file: &File,
    cancelled: &dyn Fn() -> bool,
) -> std::result::Result<Rendered, SeekError> {
    // A script registered before registration required the block: uv
    // would refuse it on every run, advising to edit a copy that is
    // rewritten before each run.
    check_metadata(text).map_err(|why| {
        SeekError::Failed(format!(
            "its script has no usable PEP 723 `# /// script` block ({why}); \
             register a new version of the converter whose script has one"
        ))
    })?;
    let path = script_file(catalog, name, version, text)
        .map_err(|e| SeekError::Failed(format!("cannot write its script into {}: {e}", catalog.join(SCRIPT_DIR).display())))?;
    let limits = settings.limits(Instant::now() + settings.converter_deadline, settings.manifest_limit, cancelled);
    let mut sync = Command::new(&settings.uv);
    sync.args(["sync", "--no-config", "--quiet", "--script"]).arg(&path);
    step(tool::run(sync, None, &limits), "uv sync")?;
    let mut find = Command::new(&settings.uv);
    find.args(["python", "find", "--no-config", "--script"]).arg(&path);
    let found = step(tool::run(find, None, &limits), "uv python find")?;
    let python = PathBuf::from(String::from_utf8_lossy(&found).trim());
    if !python.is_absolute() {
        return Err(SeekError::Failed(format!(
            "uv python find named no interpreter: {:?}",
            String::from_utf8_lossy(&found).trim()
        )));
    }
    // Fail closed: only the environment uv prepared for this script.
    let Some(env) = script_environment(&python, &path) else {
        return Err(SeekError::Failed(format!(
            "uv python find named {}, which is not in the environment uv sync prepared for the script; \
             the converter does not run without its dependencies (is UV_NO_CACHE set? it is not supported)",
            python.display()
        )));
    };
    let mut cmd = Command::new(&python);
    cmd.arg(&path)
        .arg(config)
        // A fixed hash seed and UTF-8 for its output, whatever the locale,
        // so that the output depends on the bytes only (DESIGN.md §4.2); no
        // script directory on `sys.path`.
        .env("PYTHONHASHSEED", "0")
        .env("PYTHONUTF8", "1")
        .env("PYTHONSAFEPATH", "1");
    // What `uv run` would set: the environment, and its programs first.
    let mut paths = vec![env.join("bin")];
    paths.extend(std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default());
    cmd.env("VIRTUAL_ENV", env);
    if let Ok(joined) = std::env::join_paths(paths) {
        cmd.env("PATH", joined);
    }
    let out = step(tool::run(cmd, Some(file), &limits), "the converter")?;
    manifest::render_jsonl(conn, &out).map_err(|m| SeekError::Failed(format!("its output: {m}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_versions_are_conservative() {
        for good in ["ia-files", "a", "0", "x.y_z-1", "2024.01.02", &"a".repeat(64)] {
            assert!(check_label(good, "name").is_ok(), "{good}");
        }
        for bad in ["", "IA", "-a", ".a", "_a", "a b", "a/b", "a@1", "a=b", "ä", "a\n", &"a".repeat(65)] {
            assert!(check_label(bad, "name").is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_script_needs_one_pep_723_script_block() {
        let block = "# /// script\n# requires-python = \">=3.12\"\n# dependencies = []\n# ///\n";
        for good in [
            format!("{block}print(1)\n"),
            format!("#!/usr/bin/env python3\n\"\"\"doc\"\"\"\n{block}"),
            "# /// script\n#\n# ///".to_string(),
            "# /// script\r\n# dependencies = []\r\n# ///\r\nprint(1)\r\n".to_string(),
            // The closing line is the last one before the comments end.
            "# /// script\n# dependencies = []\n# ///\n# a comment\n# ///\nprint(1)\n".to_string(),
            format!("# /// pyproject\n# [tool]\n# ///\n\n{block}"),
        ] {
            assert_eq!(check_metadata(&good), Ok(()), "{good:?}");
        }
        for (bad, says) in [
            ("print(1)\n".to_string(), "no `# /// script` block"),
            ("# /// pyproject\n# [tool.x]\n# ///\nprint(1)\n".to_string(), "a `# /// pyproject` block, but no"),
            ("# /// script\n# dependencies = []\nprint(1)\n".to_string(), "not followed by comment lines and a closing"),
            ("# /// script\n# ///\n".to_string(), "not followed by"),
            ("# /// script\n#dependencies = []\n# ///\n".to_string(), "not followed by"),
            ("  # /// script\n# x\n# ///\n".to_string(), "no `# /// script` block"),
            (format!("{block}\n{block}"), "2 `# /// script` blocks"),
            // As PEP 723's expression reads it, a block runs to the last
            // `# ///` of its comment lines, swallowing a block right after.
            (format!("# /// pyproject\n# [tool]\n# ///\n{block}"), "a `# /// pyproject` block, but no"),
        ] {
            let e = check_metadata(&bad).unwrap_err();
            assert!(e.contains(says), "{bad:?}: {e}");
        }
    }

    #[test]
    fn a_diagnostic_keeps_the_end_of_standard_error() {
        assert_eq!(stderr_tail("  oops\n"), "oops");
        let long = format!("{}ä{}", "x".repeat(2000), "y".repeat(999));
        let tail = stderr_tail(&long);
        assert!(tail.starts_with('…') && tail.ends_with('y'), "{tail}");
        assert!(tail.len() <= STDERR_KEPT + '…'.len_utf8(), "{}", tail.len());
    }
}
