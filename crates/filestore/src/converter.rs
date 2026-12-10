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

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::json;

use crate::ids::now_ms;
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
}
