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

/// Write `text` to the converter's file in the catalog, unless it holds it
/// already. The path stays the same for a name and version, because `uv`
/// keeps a script's environment by its path: the next run finds it.
fn script_file(catalog: &Path, name: &str, version: &str, text: &str) -> io::Result<PathBuf> {
    let dir = catalog.join(SCRIPT_DIR);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{name}-{version}.py"));
    if std::fs::read(&path).ok().as_deref() != Some(text.as_bytes()) {
        let tmp = dir.join(format!(".{name}-{version}.py.tmp"));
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

/// Run converter `name` `version`, whose stored text is `text`, on the open
/// file with its canonical configuration `config`, and render what it
/// prints as JSON Lines. It runs as `uv run --script`, from a file the text
/// is written to in the catalog, through `tool::run`: the file is its
/// descriptor 3 and never a path, `config` its only argument, and its
/// deadline (`Settings::converter_deadline`) covers `uv` installing the
/// script's dependencies. `--no-config` and `--no-project` keep `uv` from
/// reading `pyproject.toml`, `uv.toml`, or `.python-version` files around
/// the catalog; the scratch directory `tool::run` gives it is in the
/// catalog, never in the managed tree.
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
) -> std::result::Result<Rendered, SeekError> {
    let path = script_file(catalog, name, version, text)
        .map_err(|e| SeekError::Failed(format!("cannot write its script into {}: {e}", catalog.join(SCRIPT_DIR).display())))?;
    let mut cmd = Command::new(&settings.uv);
    cmd.args(["run", "--no-config", "--no-project", "--quiet", "--script"])
        .arg(&path)
        .arg(config)
        // A fixed hash seed and UTF-8 for its output, whatever the locale,
        // so that the output depends on the bytes only (DESIGN.md §4.2); no
        // script directory on `sys.path`.
        .env("PYTHONHASHSEED", "0")
        .env("PYTHONUTF8", "1")
        .env("PYTHONSAFEPATH", "1");
    let limits = settings.limits(Instant::now() + settings.converter_deadline, settings.manifest_limit);
    match tool::run(cmd, Some(file), &limits) {
        Ok(f) if f.status.success() => manifest::render_jsonl(conn, &f.stdout).map_err(|m| SeekError::Failed(format!("its output: {m}"))),
        Ok(f) => {
            let how = match f.status.code() {
                Some(c) => format!("exit status {c}"),
                None => f.failure(),
            };
            let tail = stderr_tail(&f.stderr);
            Err(SeekError::Failed(if tail.is_empty() { how } else { format!("{how}; standard error: {tail}") }))
        }
        Err(ToolError::Missing) => Err(SeekError::Missing("uv".into())),
        Err(ToolError::Timeout) => Err(SeekError::Timeout("uv".into())),
        Err(ToolError::Failed(m)) => Err(SeekError::Failed(format!("uv: {m}"))),
    }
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
    fn a_diagnostic_keeps_the_end_of_standard_error() {
        assert_eq!(stderr_tail("  oops\n"), "oops");
        let long = format!("{}ä{}", "x".repeat(2000), "y".repeat(999));
        let tail = stderr_tail(&long);
        assert!(tail.starts_with('…') && tail.ends_with('y'), "{tail}");
        assert!(tail.len() <= STDERR_KEPT + '…'.len_utf8(), "{}", tail.len());
    }
}
