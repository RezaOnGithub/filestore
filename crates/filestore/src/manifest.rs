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
use serde_json::value::RawValue;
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

// ----- reading -----------------------------------------------------------------

/// The converter that rendered a manifest: `GET /api/converters/{name}/{version}`
/// has its script.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ConverterRef {
    pub name: String,
    pub version: String,
}

/// A manifest: its Blob, the identity that rendered it, and its records'
/// count.
#[derive(Serialize, Clone, Debug)]
pub struct ManifestView {
    /// `manifest_…`
    pub id: String,
    pub blob: String,
    /// `builtin` or `converter`: which namespace `name` is in.
    pub kind: String,
    pub name: String,
    pub version: String,
    /// The canonical configuration, JSON text.
    pub config: String,
    /// When a converter rendered it.
    pub converter: Option<ConverterRef>,
    pub records: i64,
    /// The scan whose read rendered it.
    pub scan: i64,
    pub created_at: i64,
    /// Current paths where its Blob is verified or plausible.
    pub paths: Vec<String>,
}

const VIEW_SELECT: &str = "SELECT m.public_id, b.public_id, m.kind, m.name, m.version, m.config, m.record_count,
        m.scan_id, m.created_at, m.blob_id
    FROM manifests m JOIN blobs b ON b.id = m.blob_id";

fn views(conn: &Connection, where_sql: &str, params: &[&dyn ToSql]) -> Result<Vec<ManifestView>> {
    let mut stmt = conn.prepare(&format!("{VIEW_SELECT} WHERE {where_sql}"))?;
    let rows: Vec<(ManifestView, i64)> = stmt
        .query_map(params, |r| {
            let kind: String = r.get(2)?;
            let (name, version): (String, String) = (r.get(3)?, r.get(4)?);
            Ok((
                ManifestView {
                    id: r.get(0)?,
                    blob: r.get(1)?,
                    converter: (kind == Kind::Converter.as_str()).then(|| ConverterRef {
                        name: name.clone(),
                        version: version.clone(),
                    }),
                    kind,
                    name,
                    version,
                    config: r.get(5)?,
                    records: r.get(6)?,
                    scan: r.get(7)?,
                    created_at: r.get(8)?,
                    paths: Vec::new(),
                },
                r.get(9)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    rows.into_iter()
        .map(|(mut v, blob)| {
            v.paths = crate::semantic::current_paths(conn, blob)?;
            Ok(v)
        })
        .collect()
}

/// The manifests of Blob row `blob`, oldest first.
pub fn of_blob(conn: &Connection, blob: i64) -> Result<Vec<ManifestView>> {
    views(conn, "m.blob_id = ?1 ORDER BY m.id", &[&blob])
}

/// Manifests listed at most.
pub const LIST_LIMIT: i64 = 2000;

/// Manifests a scan's view lists at most.
pub const OF_SCAN_LIMIT: i64 = 1000;

/// The manifests that scan `scan`'s reads made, oldest first, at most
/// `OF_SCAN_LIMIT`.
pub fn of_scan(conn: &Connection, scan: i64) -> Result<Vec<ManifestView>> {
    views(conn, &format!("m.scan_id = ?1 ORDER BY m.id LIMIT {OF_SCAN_LIMIT}"), &[&scan])
}

/// Which manifests to list (`GET /api/manifests`).
#[derive(Deserialize, Clone, Debug, Default)]
pub struct ManifestQuery {
    /// Those of a Blob, a public ID.
    pub blob: Option<String>,
    /// Those of the content of the current file at a path (the text form).
    pub path: Option<String>,
    /// Those with a current path that contains this text, or whose
    /// rendering's name, or name and version, does; ASCII letters match
    /// regardless of case, as in a path search.
    pub q: Option<String>,
    /// Manifests to skip, of those that match.
    pub offset: Option<i64>,
    /// Manifests to give: 1 to `LIST_LIMIT`, `LIST_LIMIT` by default.
    pub limit: Option<i64>,
}

/// A page of the manifests that match a query, newest first.
#[derive(Serialize, Debug)]
pub struct ManifestPage {
    pub manifests: Vec<ManifestView>,
    /// Manifests that match, on this page or not.
    pub total: i64,
    pub offset: i64,
    pub limit: i64,
}

/// Manifests, newest first: every one, those of a Blob, or those of the
/// content of the current file at a path, as views of the file show it:
/// verified or plausible; with `q`, those whose current path or rendering
/// contains it; a page of them. A path with no current occurrence is not
/// found; a file whose content is unidentified or ruled out has none.
pub fn page(conn: &Connection, q: &ManifestQuery) -> Result<ManifestPage> {
    let offset = q.offset.unwrap_or(0);
    let limit = q.limit.unwrap_or(LIST_LIMIT);
    if offset < 0 {
        return Err(Error::Invalid("`offset` must not be negative".into()));
    }
    if !(1..=LIST_LIMIT).contains(&limit) {
        return Err(Error::Invalid(format!("`limit` must be from 1 to {LIST_LIMIT}")));
    }
    // The Blob the manifests must be of, if any.
    let blob: Option<i64> = match (&q.blob, &q.path) {
        (Some(_), Some(_)) => return Err(Error::Invalid("give `blob` or `path`, not both".into())),
        (Some(b), None) => Some(crate::semantic::blob_id(conn, b)?),
        (None, Some(p)) => {
            let bytes = pathenc::decode_relative(p)?;
            let current: Option<Option<i64>> = conn
                .query_row(
                    "SELECT CASE WHEN o.content IN ('verified', 'plausible') THEN o.content_blob_id END
                     FROM occurrences o JOIN locations l ON l.id = o.location_id
                     WHERE l.path = ?1 AND o.ended_seq IS NULL AND o.epoch_id = (SELECT max(id) FROM epochs)",
                    [&bytes],
                    |r| r.get(0),
                )
                .optional()?;
            match current {
                None => return Err(Error::NotFound(format!("current file {p:?}"))),
                Some(None) => return Ok(ManifestPage { manifests: Vec::new(), total: 0, offset, limit }),
                Some(row) => row,
            }
        }
        (None, None) => None,
    };
    let text = q.q.as_deref().map(str::trim).filter(|t| !t.is_empty());
    let pattern = text.map(crate::query::contains_pattern);
    let (typed, decoded) = match text.map(crate::query::path_needles) {
        Some((t, d)) => (Some(t), d),
        None => (None, None),
    };
    let cond = format!(
        "(?1 IS NULL OR m.blob_id = ?1)
        AND (?2 IS NULL OR lower(m.name) LIKE ?2 ESCAPE '\\' OR lower(m.name || ' ' || m.version) LIKE ?2 ESCAPE '\\'
             OR EXISTS (SELECT 1 FROM occurrences o JOIN locations l ON l.id = o.location_id
                        WHERE o.content_blob_id = m.blob_id AND o.content IN ('verified', 'plausible')
                          AND o.ended_seq IS NULL AND o.epoch_id = (SELECT max(id) FROM epochs)
                          AND {}))",
        crate::query::path_matches(3, 4)
    );
    let total: i64 =
        conn.query_row(&format!("SELECT count(*) FROM manifests m WHERE {cond}"), params![blob, pattern, typed, decoded], |r| r.get(0))?;
    let manifests = views(conn, &format!("{cond} ORDER BY m.id DESC LIMIT ?5 OFFSET ?6"), &[&blob, &pattern, &typed, &decoded, &limit, &offset])?;
    Ok(ManifestPage { manifests, total, offset, limit })
}

/// The manifests of a Blob, or of the content of the current file at a
/// path, or every one, as `page` gives them with no other bounds: its
/// first page.
pub fn list(conn: &Connection, blob: Option<&str>, path: Option<&str>) -> Result<Vec<ManifestView>> {
    let q = ManifestQuery { blob: blob.map(String::from), path: path.map(String::from), ..Default::default() };
    Ok(page(conn, &q)?.manifests)
}

/// Manifest `id`, with its row.
fn find(conn: &Connection, id: &str) -> Result<(i64, ManifestView)> {
    let row: i64 = conn
        .query_row("SELECT id FROM manifests WHERE public_id = ?1", [id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| Error::NotFound(id.to_string()))?;
    let view = views(conn, "m.id = ?1", &[&row])?.pop().expect("the manifest exists");
    Ok((row, view))
}

/// Manifest `id` (`manifest_…`).
pub fn detail(conn: &Connection, id: &str) -> Result<ManifestView> {
    Ok(find(conn, id)?.1)
}

/// Records returned at most, and by default.
pub const RECORDS_LIMIT: i64 = 1000;
pub const RECORDS_DEFAULT: i64 = 100;

/// Which records of a manifest to return.
#[derive(Deserialize, Clone, Debug, Default)]
pub struct RecordQuery {
    /// Records to skip, of those that match.
    pub offset: Option<i64>,
    /// Records to return: 1 to `RECORDS_LIMIT`, `RECORDS_DEFAULT` by default.
    pub limit: Option<i64>,
    /// A SQLite JSON path that must exist in the record, `null` included.
    pub path: Option<String>,
    /// A JSON value the element at `path` must equal: the same JSON type
    /// (integers and reals differ, as do `true` and `1`) and the same
    /// value: integers exactly, as their text (a JSON integer has one way
    /// to be written, but for `-0`), whatever their size; reals as 64-bit
    /// floating point; strings after unescaping; arrays and objects as
    /// their minified text.
    pub equals: Option<String>,
    /// Text the record's minified JSON must contain, case and all.
    pub contains: Option<String>,
    /// A SQLite JSON path: give, instead of each record, the element at
    /// it (`RecordsPage::values`).
    pub select: Option<String>,
    /// `false`: each record without its data, its links only. Records
    /// never change and their links do, so a view that holds a page can
    /// refresh the links alone.
    pub data: Option<bool>,
}

/// The element at a `select` path of one record.
#[derive(Serialize, Debug)]
pub struct SelectedView {
    pub ordinal: i64,
    /// The path names an element of the record, a JSON `null` included.
    pub found: bool,
    /// Its JSON as stored; null when not found.
    pub value: Option<Box<RawValue>>,
}

/// One record, its JSON as stored, numbers and key order included, with
/// the current links that name it.
#[derive(Serialize, Debug)]
pub struct RecordView {
    pub ordinal: i64,
    /// Left out with `data=false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Box<RawValue>>,
    /// The first `links::RECORD_LINKS_LIMIT` current links that name the
    /// record, by statement and line.
    pub links: Vec<crate::links::RecordLink>,
    /// All of them.
    pub links_total: usize,
}

/// A page of the records that match a query, by ordinal.
#[derive(Serialize, Debug)]
pub struct RecordsPage {
    pub manifest: String,
    /// Records that match, on this page or not.
    pub total: i64,
    pub offset: i64,
    pub limit: i64,
    /// Without `select`; empty with it.
    pub records: Vec<RecordView>,
    /// With `select`, the element at that path of each record of the page;
    /// empty without it.
    pub values: Vec<SelectedView>,
    /// The first current links to the manifest as a whole, naming no
    /// record, and how many there are: the same on every page.
    pub links_to_manifest: Vec<crate::links::RecordLink>,
    pub links_to_manifest_total: usize,
}

/// The records of manifest `id` that match `q`, a page of them, or with
/// `select` the element at that path of each.
pub fn records(conn: &Connection, id: &str, q: &RecordQuery) -> Result<RecordsPage> {
    let offset = q.offset.unwrap_or(0);
    let limit = q.limit.unwrap_or(RECORDS_DEFAULT);
    if offset < 0 {
        return Err(Error::Invalid("`offset` must not be negative".into()));
    }
    if !(1..=RECORDS_LIMIT).contains(&limit) {
        return Err(Error::Invalid(format!("`limit` must be from 1 to {RECORDS_LIMIT}")));
    }
    for p in [&q.path, &q.select].into_iter().flatten() {
        check_path(p).map_err(Error::Invalid)?;
    }
    if let Some(v) = &q.equals {
        if q.path.is_none() {
            return Err(Error::Invalid("`equals` compares the element at `path`; give `path` too".into()));
        }
        serde_json::from_str::<IgnoredAny>(v).map_err(|e| {
            Error::Invalid(format!("`equals` is not a JSON value ({e}); a string needs its quotes: \"…\""))
        })?;
    }
    let contains = q.contains.as_deref().filter(|c| !c.is_empty());
    let (row, _) = find(conn, id)?;
    let cond = "manifest_id = ?1
        AND (?2 IS NULL OR json_type(data, ?2) IS NOT NULL)
        AND (?3 IS NULL OR (json_type(data, ?2) IS json_type(?3) AND
             CASE json_type(?3) WHEN 'integer' THEN (data -> ?2) = json(?3)
                                ELSE (data ->> ?2) IS (?3 ->> '$') END))
        AND (?4 IS NULL OR instr(json(data), ?4) > 0)";
    let filter = params![row, q.path, q.equals, contains];
    let total: i64 = conn.query_row(&format!("SELECT count(*) FROM manifest_records WHERE {cond}"), filter, |r| r.get(0))?;
    let (links_to_manifest, links_to_manifest_total) = crate::links::whole_links(conn, row)?;
    let mut page = RecordsPage {
        manifest: id.to_string(),
        total,
        offset,
        limit,
        records: Vec::new(),
        values: Vec::new(),
        links_to_manifest,
        links_to_manifest_total,
    };
    if let Some(select) = &q.select {
        let mut stmt = conn.prepare(&format!(
            "SELECT ordinal, json_type(data, ?7) IS NOT NULL, data -> ?7 FROM manifest_records WHERE {cond}
             ORDER BY ordinal LIMIT ?5 OFFSET ?6"
        ))?;
        let rows: Vec<(i64, bool, Option<String>)> = stmt
            .query_map(params![row, q.path, q.equals, contains, limit, offset, select], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        page.values = rows
            .into_iter()
            .map(|(ordinal, found, text)| Ok(SelectedView { ordinal, found, value: text.map(RawValue::from_string).transpose()? }))
            .collect::<Result<_>>()?;
        return Ok(page);
    }
    let text = if q.data.unwrap_or(true) { "json(data)" } else { "NULL" };
    let mut stmt = conn.prepare(&format!(
        "SELECT ordinal, {text} FROM manifest_records WHERE {cond} ORDER BY ordinal LIMIT ?5 OFFSET ?6"
    ))?;
    let rows: Vec<(i64, Option<String>)> = stmt
        .query_map(params![row, q.path, q.equals, contains, limit, offset], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let ordinals: Vec<i64> = rows.iter().map(|r| r.0).collect();
    let mut linked = crate::links::record_links(conn, row, &ordinals)?;
    page.records = rows
        .into_iter()
        .map(|(ordinal, text)| {
            let (links, links_total) = linked.remove(&ordinal).unwrap_or_default();
            Ok(RecordView { ordinal, data: text.map(RawValue::from_string).transpose()?, links, links_total })
        })
        .collect::<Result<_>>()?;
    Ok(page)
}

// ----- what links name ---------------------------------------------------------

/// The JSON text of a value a link names, inlined in views, at most.
pub const VALUE_LIMIT: usize = 4096;

/// What one path names in a record.
#[derive(Debug)]
pub struct Named {
    /// The path names an element of the record, a JSON `null` included.
    pub exists: bool,
    /// Its JSON text, when asked for and at most `VALUE_LIMIT` bytes.
    pub value: Option<Box<RawValue>>,
    /// It exists, and is larger than that.
    pub omitted: bool,
}

/// What each of `paths` (checked with `check_path`) names in record
/// `ordinal` of manifest row `manifest`; `None` when there is no such
/// record. One query for all of them, the record bound once: a statement
/// can name thousands of entries of one large record, and reading the
/// record from its table for each would copy it each time.
pub fn lookup(conn: &Connection, manifest: i64, ordinal: i64, paths: &[&str], values: bool) -> Result<Option<Vec<Named>>> {
    let record: Option<Vec<u8>> = conn
        .prepare_cached("SELECT data FROM manifest_records WHERE manifest_id = ?1 AND ordinal = ?2")?
        .query_row(params![manifest, ordinal], |r| r.get(0))
        .optional()?;
    let Some(record) = record else { return Ok(None) };
    // A container whose stored form is this large is not rendered at all:
    // its text would be larger than the limit anyway.
    let guard = 2 * VALUE_LIMIT as i64;
    // Each path's type is looked up once: finding an array's Nth element
    // walks the array, so every lookup counts.
    let mut stmt = conn.prepare_cached(
        "WITH t AS MATERIALIZED (SELECT e.key AS k, e.value AS p, json_type(?1, e.value) AS ty FROM json_each(?2) e)
         SELECT k, ty IS NOT NULL,
                CASE WHEN NOT ?3 OR ty IS NULL THEN NULL
                     WHEN ty IN ('object', 'array') AND length(jsonb_extract(?1, p)) > ?4 THEN NULL
                     ELSE ?1 -> p END
         FROM t",
    )?;
    let mut out: Vec<Named> = paths.iter().map(|_| Named { exists: false, value: None, omitted: false }).collect();
    let rows = stmt.query_map(params![record, serde_json::to_string(paths)?, values, guard], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?, r.get::<_, Option<String>>(2)?))
    })?;
    for row in rows {
        let (i, exists, text) = row?;
        let named = &mut out[i as usize];
        named.exists = exists;
        if values && exists {
            match text.filter(|t| t.len() <= VALUE_LIMIT) {
                Some(t) => named.value = Some(RawValue::from_string(t)?),
                None => named.omitted = true,
            }
        }
    }
    Ok(Some(out))
}

/// What a link names: `(manifest row, record ordinal, entry)`.
pub type Key<'a> = (i64, i64, Option<&'a str>);

/// One response inlines the values of at most this many links, the first
/// that name a record or an entry; later ones are not even looked up.
pub const VALUES_PER_RESPONSE: usize = 1000;
/// And of those, values until this much JSON text.
pub const VALUE_BYTES_PER_RESPONSE: usize = 256 << 10;

/// The value each link names, in the order given: its entry, or without
/// one its record, within the limits of one response. The first
/// `VALUES_PER_RESPONSE` links are looked up, and their values inlined in
/// order until `VALUE_BYTES_PER_RESPONSE` bytes of JSON text; every value
/// after that, and every link after those, is `omitted`, as a value too
/// large on its own is.
pub fn values(conn: &Connection, links: &[Key]) -> Result<Vec<Named>> {
    let mut out: Vec<Named> = links.iter().map(|_| Named { exists: false, value: None, omitted: true }).collect();
    let looked = links.len().min(VALUES_PER_RESPONSE);
    let mut groups: Vec<((i64, i64), Vec<usize>)> = Vec::new();
    let mut at: HashMap<(i64, i64), usize> = HashMap::new();
    for (i, (m, r, _)) in links[..looked].iter().enumerate() {
        let g = *at.entry((*m, *r)).or_insert_with(|| {
            groups.push(((*m, *r), Vec::new()));
            groups.len() - 1
        });
        groups[g].1.push(i);
    }
    for ((m, r), idx) in groups {
        let paths: Vec<&str> = idx.iter().map(|&i| links[i].2.unwrap_or("$")).collect();
        match lookup(conn, m, r, &paths, true)? {
            Some(found) => {
                for (i, named) in idx.into_iter().zip(found) {
                    out[i] = named;
                }
            }
            None => {
                for i in idx {
                    out[i].omitted = false;
                }
            }
        }
    }
    let mut used = 0;
    for named in out[..looked].iter_mut() {
        if let Some(v) = &named.value {
            if used + v.get().len() > VALUE_BYTES_PER_RESPONSE {
                used = VALUE_BYTES_PER_RESPONSE + 1;
                named.value = None;
                named.omitted = true;
            } else {
                used += v.get().len();
            }
        }
    }
    Ok(out)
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
