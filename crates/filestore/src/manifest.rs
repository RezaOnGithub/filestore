//! Manifests (DESIGN.md §12.1): Blobs whose content an extractor has
//! rendered as JSON records, stored one row per record as SQLite JSONB.
//!
//! The built-in extractors `json` (the document is one record) and `jsonl`
//! (one record per line) render files that are JSON already; a converter
//! (`converter.rs`) renders any other format, and its standard output is
//! judged by the `jsonl` rules. What a record is (OPEN_QUESTIONS.md Q17):
//!
//! * any JSON value, strictly as RFC 8259 has it (serde_json's parser: no
//!   comments, no trailing commas, no `NaN`);
//! * JSON Lines is UTF-8, every line one JSON value, which JSON whitespace
//!   may surround (so a `\r` before the `\n` is allowed), and only the
//!   final line terminator is optional. A blank line, a byte-order mark,
//!   or trailing garbage fails the whole manifest; an empty file is a
//!   manifest with no records;
//! * a JSON document is UTF-8 and one JSON value; an empty file is not.
//!
//! Admission is all or nothing: any failure leaves no manifest, and its
//! message becomes a diagnostic. A rendering's records are hashed
//! (`Rendered::hash`), whitespace aside, so that a re-run can tell the same
//! records from others without reading the stored ones back.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, ToSql, params};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ids::{new_public_id, now_ms};
use crate::scan::{Target, TargetKind};
use crate::{Error, Result, pathenc};

/// The built-in extractors that render manifests, and their version.
pub const JSON: &str = "json";
pub const JSONL: &str = "jsonl";
pub const BUILTIN_VERSION: &str = "1";
/// The most bytes a built-in rendering buffers, and a converter may print.
pub const DEFAULT_LIMIT: usize = 64 << 20;

// ----- requests and identities --------------------------------------------

/// A rendering that a Verify request asks for on a file target (§12.1),
/// which makes the file a manifest: a built-in extractor by name, or a
/// registered converter by name and version, with its configuration. The
/// two are separate namespaces (OPEN_QUESTIONS.md Q17), so a converter
/// called `json` is named as a converter.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ManifestRequest {
    /// `json` or `jsonl`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extractor: Option<String>,
    /// A registered converter's name; `version` names its version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// A converter's configuration, a JSON object, `{}` when absent. The
    /// built-in extractors take none.
    #[serde(default = "empty_object")]
    pub config: Value,
}

fn empty_object() -> Value {
    json!({})
}

impl ManifestRequest {
    /// Check the request's form; the converter is looked up when the scan
    /// is submitted.
    pub fn check(&self) -> Result<()> {
        if !self.config.is_object() {
            return Err(Error::Invalid("a manifest's `config` must be a JSON object".into()));
        }
        match (&self.extractor, &self.converter) {
            (Some(x), None) => {
                if x != JSON && x != JSONL {
                    return Err(Error::Invalid(format!(
                        "no built-in extractor {x:?} renders manifests: they are json and jsonl; \
                         name a registered converter with `converter` and `version`"
                    )));
                }
                if self.version.is_some() {
                    return Err(Error::Invalid(format!("the built-in extractor {x} takes no `version`")));
                }
                if self.config.as_object().is_some_and(|m| !m.is_empty()) {
                    return Err(Error::Invalid(format!("the built-in extractor {x} takes no configuration")));
                }
                Ok(())
            }
            (None, Some(c)) if self.version.is_none() => {
                Err(Error::Invalid(format!("a converter is named with its version: `version` is missing for {c}")))
            }
            (None, Some(_)) => Ok(()),
            _ => Err(Error::Invalid(
                "a manifest request names either `extractor` (json or jsonl) or a `converter` with its `version`".into(),
            )),
        }
    }

    /// The canonical configuration: the object's JSON text, keys sorted.
    pub fn config_text(&self) -> String {
        self.config.to_string()
    }

    fn sort_key(&self) -> (Option<&str>, Option<&str>, Option<&str>, String) {
        (
            self.extractor.as_deref(),
            self.converter.as_deref(),
            self.version.as_deref(),
            self.config_text(),
        )
    }
}

/// Requests sorted, each once.
pub fn normalize(requests: &[ManifestRequest]) -> Result<Vec<ManifestRequest>> {
    for r in requests {
        r.check()?;
    }
    let mut out = requests.to_vec();
    out.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
    out.dedup();
    Ok(out)
}

/// Which namespace a manifest's identity is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Builtin,
    Converter,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Builtin => "builtin",
            Kind::Converter => "converter",
        }
    }
}

/// What renders a manifest: an identity (kind, name, version, canonical
/// configuration), and for a converter its row.
#[derive(Clone, Debug)]
pub struct Rendering {
    pub kind: Kind,
    pub name: String,
    pub version: String,
    pub config: String,
    pub converter: Option<i64>,
}

impl Rendering {
    /// How diagnostics name it.
    pub fn label(&self) -> String {
        match self.kind {
            Kind::Builtin => self.name.clone(),
            Kind::Converter => format!("converter {} {}", self.name, self.version),
        }
    }

    /// As `scans.policy` records it.
    pub fn identity(&self) -> Value {
        json!({"kind": self.kind.as_str(), "name": self.name, "version": self.version, "config": self.config})
    }
}

/// The row of converter `name` version `version`; not found otherwise.
pub fn converter_row(conn: &Connection, name: &str, version: &str) -> Result<i64> {
    conn.query_row(
        "SELECT id FROM converters WHERE name = ?1 AND version = ?2",
        params![name, version],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| Error::NotFound(format!("converter {name} version {version} (register it first)")))
}

/// The rendering a request names.
pub fn rendering(conn: &Connection, r: &ManifestRequest) -> Result<Rendering> {
    r.check()?;
    Ok(match (&r.extractor, &r.converter, &r.version) {
        (Some(x), _, _) => Rendering {
            kind: Kind::Builtin,
            name: x.clone(),
            version: BUILTIN_VERSION.into(),
            config: r.config_text(),
            converter: None,
        },
        (None, Some(name), Some(version)) => Rendering {
            kind: Kind::Converter,
            name: name.clone(),
            version: version.clone(),
            config: r.config_text(),
            converter: Some(converter_row(conn, name, version)?),
        },
        _ => unreachable!("checked"),
    })
}

/// Renderings, each once, and by root-relative path the indices of those
/// that render the file there.
pub type Renderings = (Vec<Rendering>, HashMap<Vec<u8>, Vec<usize>>);

/// The renderings a scan's targets ask for, and the files they render:
/// every file target that names some, wherever the scan reaches the file.
pub fn renderings(conn: &Connection, targets: &[Target]) -> Result<Renderings> {
    let mut all: Vec<Rendering> = Vec::new();
    let mut at: HashMap<Vec<u8>, Vec<usize>> = HashMap::new();
    for t in targets.iter().filter(|t| t.kind == TargetKind::File) {
        for req in &t.manifests {
            let r = rendering(conn, req)?;
            let same = |o: &Rendering| (o.kind, &o.name, &o.version, &o.config) == (r.kind, &r.name, &r.version, &r.config);
            let i = match all.iter().position(same) {
                Some(i) => i,
                None => {
                    all.push(r);
                    all.len() - 1
                }
            };
            let list = at.entry(pathenc::decode_relative(&t.path)?).or_default();
            if !list.contains(&i) {
                list.push(i);
            }
        }
    }
    Ok((all, at))
}

// ----- admission -------------------------------------------------------------

/// Whether the content with this digest has a manifest of this identity.
/// The digest stays in the catalog: it only selects the Blob.
pub fn exists(conn: &Connection, digest: &[u8; 32], r: &Rendering) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM manifests m JOIN blobs b ON b.id = m.blob_id
             WHERE b.digest = ?1 AND m.kind = ?2 AND m.name = ?3 AND m.version = ?4 AND m.config = ?5)",
        )?
        .query_row(params![digest.as_slice(), r.kind.as_str(), r.name, r.version, r.config], |row| row.get(0))?)
}

/// What admitting a rendering did.
#[derive(Debug, PartialEq, Eq)]
pub enum Admitted {
    /// A new manifest, with this public ID.
    New(String),
    /// The Blob has this manifest already, with the same records.
    Same,
    /// The Blob has this manifest already, from this scan, with other
    /// records: the earlier one stays (§4.2).
    Conflict(i64),
}

/// Records inserted by one statement.
const INSERT_BATCH: usize = 100;

/// Admit a rendering of Blob `blob`'s bytes, read by `read` in scan
/// `scan`: one manifest per Blob and identity, inserted with all of its
/// records. Runs inside the read's savepoint, with the content result.
pub fn admit(conn: &Connection, blob: i64, scan: i64, read: i64, r: &Rendering, out: &Rendered) -> Result<Admitted> {
    let stored: Option<(Vec<u8>, i64)> = conn
        .prepare_cached(
            "SELECT records_hash, scan_id FROM manifests
             WHERE blob_id = ?1 AND kind = ?2 AND name = ?3 AND version = ?4 AND config = ?5",
        )?
        .query_row(params![blob, r.kind.as_str(), r.name, r.version, r.config], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    match stored {
        Some((hash, _)) if hash == out.hash => return Ok(Admitted::Same),
        Some((_, other)) => return Ok(Admitted::Conflict(other)),
        None => {}
    }
    let public = new_public_id("manifest");
    conn.prepare_cached(
        "INSERT INTO manifests (public_id, blob_id, kind, name, version, config, converter_id, record_count,
                                records_hash, scan_id, read_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )?
    .execute(params![
        public,
        blob,
        r.kind.as_str(),
        r.name,
        r.version,
        r.config,
        r.converter,
        out.records.len() as i64,
        out.hash.as_slice(),
        scan,
        read,
        now_ms()
    ])?;
    let manifest = conn.last_insert_rowid();
    for (n, chunk) in out.records.chunks(INSERT_BATCH).enumerate() {
        let first = (n * INSERT_BATCH) as i64;
        let ordinals: Vec<i64> = (first..first + chunk.len() as i64).collect();
        let mut values: Vec<&dyn ToSql> = Vec::with_capacity(3 * chunk.len());
        for (ordinal, data) in ordinals.iter().zip(chunk) {
            values.extend([&manifest as &dyn ToSql, ordinal, data]);
        }
        let rows = vec!["(?, ?, ?)"; chunk.len()].join(", ");
        conn.prepare_cached(&format!("INSERT INTO manifest_records (manifest_id, ordinal, data) VALUES {rows}"))?
            .execute(values.as_slice())?;
    }
    Ok(Admitted::New(public))
}

/// The records rendered from one Blob's bytes, ready to admit.
#[derive(Debug)]
pub struct Rendered {
    /// Each record as SQLite JSONB, in order.
    pub records: Vec<Vec<u8>>,
    /// BLAKE3 of the records' text without whitespace outside strings, each
    /// followed by a newline. A hash of derived data, kept in the catalog
    /// only.
    pub hash: [u8; 32],
}

/// Collects records: each converted to JSONB by SQLite, which stores it,
/// and hashed.
struct Records<'c> {
    conn: &'c Connection,
    hasher: blake3::Hasher,
    records: Vec<Vec<u8>>,
}

impl<'c> Records<'c> {
    fn new(conn: &'c Connection) -> Records<'c> {
        Records {
            conn,
            hasher: blake3::Hasher::new(),
            records: Vec::new(),
        }
    }

    /// Add a record, given as JSON text that serde_json has accepted.
    fn add(&mut self, text: &str) -> Result<(), String> {
        let jsonb: Vec<u8> = self
            .conn
            .prepare_cached("SELECT jsonb(?1)")
            .and_then(|mut s| s.query_row([text], |r| r.get(0)))
            .map_err(|e| format!("SQLite cannot store it: {e}"))?;
        hash_minified(&mut self.hasher, text.as_bytes());
        self.hasher.update(b"\n");
        self.records.push(jsonb);
        Ok(())
    }

    fn finish(self) -> Rendered {
        Rendered {
            records: self.records,
            hash: *self.hasher.finalize().as_bytes(),
        }
    }
}

/// Feed the hasher `text`, valid JSON, without the whitespace outside its
/// strings: the same records give the same hash however they are spaced.
fn hash_minified(hasher: &mut blake3::Hasher, text: &[u8]) {
    let (mut in_string, mut escaped, mut run) = (false, false, 0);
    for (i, &b) in text.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            hasher.update(&text[run..i]);
            run = i + 1;
        } else if b == b'"' {
            in_string = true;
        }
    }
    hasher.update(&text[run..]);
}

/// serde_json's message without its position, which the caller states.
fn bare(e: &serde_json::Error) -> String {
    let m = e.to_string();
    match m.rsplit_once(" at line ") {
        Some((head, _)) => head.to_string(),
        None => m,
    }
}

/// The bytes as text: UTF-8 without a byte-order mark.
fn text(bytes: &[u8]) -> Result<&str, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| {
        let at = e.valid_up_to();
        let line = bytes[..at].iter().filter(|&&b| b == b'\n').count() + 1;
        format!("it is not UTF-8: line {line} has an invalid byte (offset {at})")
    })?;
    if text.starts_with('\u{FEFF}') {
        return Err("it starts with a byte-order mark".into());
    }
    Ok(text)
}

/// Render JSON Lines: one record per line. The error says why not.
pub fn render_jsonl(conn: &Connection, bytes: &[u8]) -> Result<Rendered, String> {
    let text = text(bytes)?;
    let mut out = Records::new(conn);
    if !text.is_empty() {
        let body = text.strip_suffix('\n').unwrap_or(text);
        for (i, line) in body.split('\n').enumerate() {
            let n = i + 1;
            if line.trim_matches([' ', '\t', '\r']).is_empty() {
                return Err(format!("line {n} is blank"));
            }
            serde_json::from_str::<IgnoredAny>(line)
                .map_err(|e| format!("line {n} is not one JSON value: {}, at column {}", bare(&e), e.column()))?;
            out.add(line).map_err(|m| format!("line {n}: {m}"))?;
        }
    }
    Ok(out.finish())
}

/// Render a JSON document as one record. The error says why not.
pub fn render_json(conn: &Connection, bytes: &[u8]) -> Result<Rendered, String> {
    let text = text(bytes)?;
    serde_json::from_str::<IgnoredAny>(text).map_err(|e| format!("it is not one JSON value: {e}"))?;
    let mut out = Records::new(conn);
    out.add(text)?;
    Ok(out.finish())
}

/// The bytes of a full read, kept for the built-in renderings, up to a
/// limit: beyond it they are dropped, and rendering fails.
pub struct Buffer {
    limit: usize,
    data: Vec<u8>,
    over: bool,
}

impl Buffer {
    pub fn new(limit: usize) -> Buffer {
        Buffer {
            limit,
            data: Vec::new(),
            over: false,
        }
    }

    pub fn feed(&mut self, chunk: &[u8]) {
        if self.over {
            return;
        }
        if self.data.len() + chunk.len() > self.limit {
            self.over = true;
            self.data = Vec::new();
        } else {
            self.data.extend_from_slice(chunk);
        }
    }

    /// The bytes, or why there are none.
    pub fn bytes(&self) -> Result<&[u8], String> {
        if self.over {
            Err(format!("the file is larger than {} bytes, the most a manifest may have", self.limit))
        } else {
            Ok(&self.data)
        }
    }
}

/// Check a SQLite JSON path (`$`, then `.key`, `."key"`, `[N]`, `[#-N]`
/// steps), as `json_extract` parses it. SQLite stops reading a path at the
/// first step that finds nothing, so a mistake after it goes unnoticed
/// there; checking first makes every malformed path an error.
pub fn check_path(path: &str) -> Result<(), String> {
    let b = path.as_bytes();
    let bad = |i: usize, what: &str| Err(format!("{path:?} is not a JSON path: {what} at offset {i}"));
    if b.first() != Some(&b'$') {
        return Err(format!("{path:?} is not a JSON path: it must start with `$`"));
    }
    if b.contains(&0) {
        return bad(b.iter().position(|&c| c == 0).unwrap_or(0), "a NUL character");
    }
    let digit = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    let mut i = 1;
    while i < b.len() {
        match b[i] {
            b'.' => {
                let at = i;
                i += 1;
                if b.get(i) == Some(&b'"') {
                    i += 1;
                    loop {
                        match b.get(i) {
                            None => return bad(at, "a quoted key without its closing quote"),
                            Some(b'"') => {
                                i += 1;
                                break;
                            }
                            Some(b'\\') if i + 1 < b.len() => i += 2,
                            Some(_) => i += 1,
                        }
                    }
                } else {
                    let start = i;
                    while i < b.len() && b[i] != b'.' && b[i] != b'[' {
                        i += 1;
                    }
                    if i == start {
                        return bad(at, "an empty key");
                    }
                }
            }
            b'[' => {
                let at = i;
                i += 1;
                let start = i;
                while digit(i) {
                    i += 1;
                }
                if i == start && b.get(i) == Some(&b'#') {
                    i += 1;
                    if b.get(i) == Some(&b'-') && digit(i + 1) {
                        i += 1;
                        while digit(i) {
                            i += 1;
                        }
                    }
                } else if i == start {
                    return bad(at, "an array index that is not a number, `#`, or `#-N`");
                }
                if b.get(i) != Some(&b']') {
                    return bad(at, "an array index without its `]`");
                }
                i += 1;
            }
            _ => return bad(i, "a step that starts with neither `.` nor `[`"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        Connection::open_in_memory().unwrap()
    }

    fn texts(c: &Connection, r: &Rendered) -> Vec<String> {
        r.records
            .iter()
            .map(|b| c.query_row("SELECT json(?1)", [b], |r| r.get(0)).unwrap())
            .collect()
    }

    #[test]
    fn json_lines_give_a_record_per_line() {
        let c = conn();
        let r = render_jsonl(&c, b"{\"a\": 1}\n[1, 2]\n\"x\"\nnull\n").unwrap();
        assert_eq!(texts(&c, &r), ["{\"a\":1}", "[1,2]", "\"x\"", "null"]);
        // The final line terminator is optional; whitespace around a value,
        // a `\r` included, is not part of it.
        let without = render_jsonl(&c, b"{\"a\": 1}\n[1, 2]\n\"x\"\nnull").unwrap();
        assert_eq!(without.hash, r.hash);
        let crlf = render_jsonl(&c, b"{\"a\":1}\r\n [1,2]\r\n\"x\"\r\nnull\r\n").unwrap();
        assert_eq!(crlf.hash, r.hash, "the same records");
        assert_eq!(texts(&c, &crlf), texts(&c, &r));
        // Other records hash differently, spaces inside strings included.
        let other = render_jsonl(&c, b"{\"a\": 2}\n[1, 2]\n\"x\"\nnull\n").unwrap();
        assert_ne!(other.hash, r.hash);
        let a = render_jsonl(&c, b"\"a b\"").unwrap();
        let b = render_jsonl(&c, b"\"ab\"").unwrap();
        assert_ne!(a.hash, b.hash);
        // So does another split of the same values.
        let one = render_jsonl(&c, b"[1,2]").unwrap();
        let two = render_jsonl(&c, b"1\n2").unwrap();
        assert_ne!(one.hash, two.hash);
    }

    #[test]
    fn an_empty_json_lines_file_has_no_records() {
        let c = conn();
        let r = render_jsonl(&c, b"").unwrap();
        assert!(r.records.is_empty());
    }

    #[test]
    fn json_lines_are_strict() {
        let c = conn();
        let fails = |bytes: &[u8], says: &str| {
            let e = render_jsonl(&c, bytes).unwrap_err();
            assert!(e.contains(says), "{:?}: {e}", String::from_utf8_lossy(bytes));
        };
        fails(b"1\n\n2\n", "line 2 is blank");
        fails(b"1\n2\n\n", "line 3 is blank");
        fails(b"\n", "line 1 is blank");
        fails(b"1\n \t\r\n2", "line 2 is blank");
        fails(b"\xEF\xBB\xBF1\n", "byte-order mark");
        fails(b"1\n{} x\n", "line 2 is not one JSON value: trailing characters");
        fails(b"1\n{\"a\": 1,}\n", "line 2 is not one JSON value");
        fails(b"[1,\n2]\n", "line 1 is not one JSON value");
        fails(b"// a comment\n", "line 1 is not one JSON value");
        fails(b"NaN\n", "line 1 is not one JSON value");
        fails(b"\"a\tb\"\n", "line 1 is not one JSON value");
        fails(b"1\n\"\xFF\"\n", "not UTF-8: line 2");
    }

    #[test]
    fn a_json_document_is_one_record() {
        let c = conn();
        let r = render_json(&c, b"{\n  \"files\": [\n    {\"name\": \"a\"}\n  ]\n}\n").unwrap();
        assert_eq!(texts(&c, &r), ["{\"files\":[{\"name\":\"a\"}]}"]);
        for (bytes, says) in [
            (&b""[..], "not one JSON value"),
            (b"  \n", "not one JSON value"),
            (b"{} {}", "trailing characters"),
            (b"\xEF\xBB\xBF{}", "byte-order mark"),
            (b"{\"a\": \"\xC3\x28\"}", "not UTF-8"),
        ] {
            let e = render_json(&c, bytes).unwrap_err();
            assert!(e.contains(says), "{bytes:?}: {e}");
        }
    }

    #[test]
    fn numbers_and_keys_are_kept_as_written() {
        let c = conn();
        let r = render_json(&c, b"{\"z\": 123456789012345678901234567890, \"a\": 1.50, \"z\": 2}").unwrap();
        assert_eq!(texts(&c, &r), ["{\"z\":123456789012345678901234567890,\"a\":1.50,\"z\":2}"]);
    }

    #[test]
    fn records_too_deep_for_sqlite_fail() {
        let c = conn();
        let deep = format!("{}{}", "[".repeat(2000), "]".repeat(2000));
        let e = render_jsonl(&c, deep.as_bytes()).unwrap_err();
        assert!(e.starts_with("line 1: SQLite cannot store it"), "{e}");
    }

    #[test]
    fn the_buffer_keeps_bytes_up_to_its_limit() {
        let mut b = Buffer::new(10);
        b.feed(b"12345");
        b.feed(b"67890");
        assert_eq!(b.bytes().unwrap(), b"1234567890");
        b.feed(b"x");
        assert!(b.bytes().unwrap_err().contains("larger than 10 bytes"));
        b.feed(b"");
        assert!(b.bytes().is_err(), "it stays over");
    }

    #[test]
    fn paths_are_checked_as_sqlite_reads_them() {
        let c = conn();
        // Every step exists here, so SQLite reads every path to its end.
        let doc = r#"{"a": {"b c": [[10, 11], {"": 1, "q\"k": 2, "d": [5, 6]}]}, "x.y": 3}"#;
        let sqlite = |p: &str| c.query_row("SELECT json_type(?1, ?2)", [doc, p], |r| r.get::<_, Option<String>>(0));
        let good = [
            "$", "$.a", "$.a.\"b c\"", "$.a.\"b c\"[0]", "$.a.\"b c\"[0][1]", "$.a.\"b c\"[#-1]", "$.a.\"b c\"[#-1].d[#-2]",
            "$.a.\"b c\"[1].\"\"", "$.a.\"b c\"[1].\"q\\\"k\"", "$.\"x.y\"", "$.a.\"b c\"[#]", "$.a.\"b c\"[007]", "$.a.\"b c\"[1].d[#-0]",
            // A key without quotes runs to the next `.` or `[`, quotes and all.
            "$.a\"b c\"",
        ];
        for p in good {
            assert_eq!(check_path(p), Ok(()), "{p}");
            assert!(sqlite(p).is_ok(), "SQLite takes {p}");
        }
        let bad = [
            "", "a", ".a", "$a", "$.", "$..a", "$.a.", "$.a[", "$.a[]", "$.a[x]", "$.a[-1]", "$.a[#-]", "$.a[#-x]", "$.a[1",
            "$.a[ 1]", "$.\"a", "$.a.\"b c\"[0]x", "$ ", "$.\"a\\",
        ];
        for p in bad {
            assert!(check_path(p).is_err(), "{p:?} passed");
        }
        // Where SQLite reads them to the end, it refuses them too.
        for p in ["$a", "$.", "$..a", "$.a.\"b c\"[x]", "$.a.\"b c\"[]", "$.a.\"b c\"[-1]", "$.a.\"b c\"[1", "$.a.\"b c\"[0]x", "$.\"a"] {
            assert!(check_path(p).is_err(), "{p:?} passed");
            assert!(sqlite(p).is_err(), "SQLite takes {p:?}");
        }
    }
}
