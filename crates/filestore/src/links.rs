//! Link statements (DESIGN.md §12.2, §13.6): commands, submitted as JSON
//! Lines, that assert that a manifest describes certain Blobs, that the
//! Blobs form a bundle with a fixed layout (§12.3), or both.
//!
//! A statement is accepted or rejected whole. Validation and path
//! resolution collect every failing line before anything is written; an
//! accepted statement, its links, and its semantic operation are inserted
//! in one atomic section. A `path` line resolves to a Blob from the
//! occurrence projection only: a statement never reads the filesystem and
//! never starts a scan. Statements are immutable afterwards, except that a
//! user can withdraw one; a correction is a new statement that `replaces`
//! the earlier one in the same atomic section.
//!
//! A statement may name a manifest (§12.1), and then its lines may point at
//! a record of it and an entry inside the record; a named entry must
//! resolve in the actual record. The manifest's own Blob is not linked to
//! anything by that: only lines link.

use std::collections::{BinaryHeap, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

use crate::ids::{new_public_id, now_ms};
use crate::{Error, Result, manifest, pathenc, semantic};

/// The format version a header's `filestore_links` must give.
pub const FORMAT_VERSION: u64 = 1;

const HEADER_MEMBERS: [&str; 7] = ["filestore_links", "manifest", "submitter", "base", "bundle", "observed_since", "replaces"];
const LINE_MEMBERS: [&str; 5] = ["blob", "path", "record", "entry", "role"];
const SUBMITTER_MEMBERS: [&str; 3] = ["name", "version", "configuration"];

/// Who produced a statement: a tool, or a frontend submitting on a user's
/// behalf, identified like an extractor.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Submitter {
    pub name: String,
    pub version: String,
    pub configuration: String,
}

/// Why one line of a rejected statement failed. `line` counts from 1, the
/// header.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub line: usize,
    /// `invalid`, `unknown_manifest`, `unknown_record`, `entry_unresolved`,
    /// `unknown_blob`, `unknown_statement`, `not_current`, or one of the
    /// path-resolution reasons of §12.2:
    /// `location_unknown`, `occurrence_unidentified`,
    /// `modified_since_verification`, `content_contradicted`,
    /// `evidence_unresolved`, `observation_too_old`.
    pub reason: String,
    /// The line's `path` as it was given, when it gives one as a string.
    pub path: Option<String>,
    pub message: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct Accepted {
    /// The statement's public ID, `stmt_…`.
    pub id: String,
    /// Its semantic operation, `op_…`.
    pub op: String,
    pub bundle: bool,
    pub links: usize,
    pub evaluated_seq: Option<i64>,
    pub replaces: Option<String>,
}

#[derive(Debug)]
pub enum Submission {
    Accepted(Accepted),
    /// Nothing was recorded.
    Rejected(Rejection),
}

/// A rejection keeps at most this many failures, the first by line.
pub const FAILURES_KEPT: usize = 1000;
/// Its message names at most this many.
pub const FAILURES_IN_MESSAGE: usize = 20;

/// A rejected statement's failures. §12.2 lists every failing line; a
/// statement can have hundreds of thousands, so the first `FAILURES_KEPT`
/// by line are kept, with the counts.
#[derive(Clone, Debug)]
pub struct Rejection {
    /// In line order; one failure or more per failing line.
    pub failures: Vec<Failure>,
    /// All failures, kept or not.
    pub total: usize,
    /// Lines with a failure.
    pub lines: usize,
}

impl Rejection {
    /// The text of an error for it, on one line: the counts and the first
    /// `FAILURES_IN_MESSAGE` failures.
    pub fn message(&self) -> String {
        let list: Vec<String> = self
            .failures
            .iter()
            .take(FAILURES_IN_MESSAGE)
            .map(|f| format!("line {}: {}: {}", f.line, f.reason, f.message))
            .collect();
        let shown = list.len();
        let more = match self.total - shown {
            0 => String::new(),
            n => format!("; and {n} more failure{}", if n == 1 { "" } else { "s" }),
        };
        format!(
            "the statement was rejected and nothing was recorded; {} line{} failed: {}{more}",
            self.lines,
            if self.lines == 1 { "" } else { "s" },
            list.join("; ")
        )
    }
}

struct Header {
    /// The header is a JSON object: the rules that depend on it apply.
    parsed: bool,
    manifest: Option<String>,
    submitter: Option<Submitter>,
    /// The decoded base; `None` when absent or invalid.
    base: Option<Vec<u8>>,
    base_valid: bool,
    bundle: bool,
    observed_since: Option<i64>,
    replaces: Option<String>,
}

struct Line {
    number: usize,
    blob: Option<String>,
    path: Option<Vec<u8>>,
    record: Option<i64>,
    entry: Option<String>,
    role: Option<String>,
}

/// A link ready to insert.
struct Link {
    blob: i64,
    relative_path: Option<Vec<u8>>,
    record: Option<i64>,
    entry: Option<String>,
    role: Option<String>,
    resolved: Option<Resolved>,
}

#[derive(Clone, Copy)]
struct Resolved {
    blob: i64,
    read: i64,
    obs: i64,
}

/// A failure, ordered by line and then by when it was found.
struct Kept(usize, usize, Failure);

impl PartialEq for Kept {
    fn eq(&self, o: &Kept) -> bool {
        (self.0, self.1) == (o.0, o.1)
    }
}
impl Eq for Kept {}
impl PartialOrd for Kept {
    fn partial_cmp(&self, o: &Kept) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Kept {
    fn cmp(&self, o: &Kept) -> std::cmp::Ordering {
        (self.0, self.1).cmp(&(o.0, o.1))
    }
}

/// The failures found so far: the first `FAILURES_KEPT` by line, in a
/// max-heap so that a later line's failure can be dropped cheaply, and
/// the counts.
#[derive(Default)]
struct Failures {
    kept: BinaryHeap<Kept>,
    total: usize,
    failing: HashSet<usize>,
}

impl Failures {
    fn add(&mut self, line: usize, reason: &str, message: impl Into<String>) {
        self.total += 1;
        self.failing.insert(line);
        if self.kept.len() == FAILURES_KEPT && self.kept.peek().is_some_and(|k| k.0 <= line) {
            return;
        }
        let failure = Failure {
            line,
            reason: reason.into(),
            path: None,
            message: message.into(),
        };
        self.kept.push(Kept(line, self.total, failure));
        if self.kept.len() > FAILURES_KEPT {
            self.kept.pop();
        }
    }

    fn is_empty(&self) -> bool {
        self.total == 0
    }

    fn into_rejection(self, given: &GivenPaths) -> Rejection {
        let mut failures: Vec<Failure> = self
            .kept
            .into_sorted_vec()
            .into_iter()
            .map(|Kept(_, _, mut f)| {
                f.path = given.get(&f.line).cloned();
                f
            })
            .collect();
        failures.truncate(FAILURES_KEPT);
        Rejection {
            failures,
            total: self.total,
            lines: self.failing.len(),
        }
    }
}

fn nonempty_string(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.trim().is_empty()).map(String::from)
}

fn unknown_members(obj: &Map<String, Value>, known: &[&str]) -> Vec<String> {
    let mut unknown: Vec<String> = obj.keys().filter(|k| !known.contains(&k.as_str())).cloned().collect();
    unknown.sort();
    unknown
}

fn parse_header(text: &str, f: &mut Failures) -> Header {
    let mut h = Header {
        parsed: false,
        manifest: None,
        submitter: None,
        base: None,
        base_valid: true,
        bundle: false,
        observed_since: None,
        replaces: None,
    };
    let obj = match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(o)) => o,
        Ok(_) => {
            f.add(1, "invalid", "the header is not a JSON object");
            return h;
        }
        Err(e) => {
            f.add(1, "invalid", format!("the header is not JSON: {e}"));
            return h;
        }
    };
    h.parsed = true;
    let unknown = unknown_members(&obj, &HEADER_MEMBERS);
    if !unknown.is_empty() {
        f.add(1, "invalid", format!("unknown header members: {}", unknown.join(", ")));
    }
    match obj.get("filestore_links") {
        None => f.add(1, "invalid", "the header has no `filestore_links`; the format version is 1"),
        Some(v) if v.as_u64() == Some(FORMAT_VERSION) => {}
        Some(v) => f.add(1, "invalid", format!("`filestore_links` is {v}; only format version 1 is known")),
    }
    match obj.get("bundle") {
        None => {}
        Some(Value::Bool(b)) => h.bundle = *b,
        Some(_) => f.add(1, "invalid", "`bundle` must be true or false"),
    }
    match obj.get("submitter") {
        None => f.add(1, "invalid", "the header has no `submitter`: every statement names the program that produced it"),
        Some(Value::Object(s)) => {
            let unknown = unknown_members(s, &SUBMITTER_MEMBERS);
            if !unknown.is_empty() {
                f.add(1, "invalid", format!("unknown submitter members: {}", unknown.join(", ")));
            }
            let field = |k: &str| s.get(k).and_then(nonempty_string);
            match (field("name"), field("version"), field("configuration")) {
                (Some(name), Some(version), Some(configuration)) if unknown.is_empty() => {
                    h.submitter = Some(Submitter { name, version, configuration });
                }
                (Some(_), Some(_), Some(_)) => {}
                _ => f.add(
                    1,
                    "invalid",
                    "`submitter` needs `name`, `version`, and `configuration`, each a non-empty string",
                ),
            }
        }
        Some(_) => f.add(1, "invalid", "`submitter` must be an object with `name`, `version`, and `configuration`"),
    }
    match obj.get("manifest") {
        None if !h.bundle => f.add(1, "invalid", "a statement that is not a bundle must name a `manifest`"),
        None => {}
        Some(v) => match nonempty_string(v) {
            Some(m) => h.manifest = Some(m),
            None => f.add(1, "invalid", "`manifest` must be a manifest ID"),
        },
    }
    match obj.get("base") {
        None => {}
        Some(Value::String(s)) => match pathenc::decode_relative(s) {
            Ok(b) => h.base = Some(b),
            Err(e) => {
                h.base_valid = false;
                f.add(1, "invalid", format!("`base`: {e}"));
            }
        },
        Some(_) => {
            h.base_valid = false;
            f.add(1, "invalid", "`base` must be a root-relative path");
        }
    }
    match obj.get("observed_since") {
        None => {}
        Some(v) => match v.as_i64().filter(|n| *n >= 1) {
            Some(n) => h.observed_since = Some(n),
            None => f.add(1, "invalid", "`observed_since` must be a publication sequence, an integer from 1"),
        },
    }
    match obj.get("replaces") {
        None => {}
        Some(v) => match nonempty_string(v) {
            Some(r) => h.replaces = Some(r),
            None => f.add(1, "invalid", "`replaces` must be a statement ID"),
        },
    }
    h
}

/// Each line's `path` as given, for its failures.
type GivenPaths = HashMap<usize, String>;

fn parse_line(number: usize, text: &str, h: &Header, f: &mut Failures, given: &mut GivenPaths) -> Option<(Line, Value)> {
    let before = f.total;
    let value: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) if text.trim().is_empty() => {
            f.add(number, "invalid", format!("the line is empty ({e})"));
            return None;
        }
        Err(e) => {
            f.add(number, "invalid", format!("the line is not JSON: {e}"));
            return None;
        }
    };
    let Value::Object(obj) = &value else {
        f.add(number, "invalid", "the line is not a JSON object");
        return None;
    };
    if let Some(p) = obj.get("path").and_then(Value::as_str) {
        given.insert(number, p.to_string());
    }
    let unknown = unknown_members(obj, &LINE_MEMBERS);
    if !unknown.is_empty() {
        f.add(number, "invalid", format!("unknown members: {}", unknown.join(", ")));
    }
    let mut line = Line {
        number,
        blob: None,
        path: None,
        record: None,
        entry: None,
        role: None,
    };
    if let Some(v) = obj.get("blob") {
        match nonempty_string(v) {
            Some(b) => line.blob = Some(b),
            None => f.add(number, "invalid", "`blob` must be a Blob ID"),
        }
    }
    if let Some(v) = obj.get("path") {
        match v.as_str().map(pathenc::decode_relative) {
            Some(Ok(p)) if !p.is_empty() => line.path = Some(p),
            Some(Ok(_)) => f.add(number, "invalid", "`path` must name a file, not the base itself"),
            Some(Err(e)) => f.add(number, "invalid", format!("`path`: {e}")),
            None => f.add(number, "invalid", "`path` must be a relative path"),
        }
    }
    if let Some(v) = obj.get("record") {
        match v.as_i64().filter(|n| *n >= 0) {
            Some(n) => line.record = Some(n),
            None => f.add(number, "invalid", "`record` must be a record ordinal, an integer from 0"),
        }
    }
    if let Some(v) = obj.get("entry") {
        match v.as_str().map(|e| (e, manifest::check_path(e))) {
            Some((e, Ok(()))) => line.entry = Some(e.to_string()),
            Some((_, Err(m))) => f.add(number, "invalid", format!("`entry`: {m}")),
            None => f.add(number, "invalid", "`entry` must be a SQLite JSON path, such as \"$.files[0]\""),
        }
    }
    if let Some(v) = obj.get("role") {
        match nonempty_string(v) {
            Some(r) => line.role = Some(r),
            None => f.add(number, "invalid", "`role` must be a non-empty string"),
        }
    }
    if !obj.contains_key("blob") && !obj.contains_key("path") {
        f.add(number, "invalid", "a line names its file by `blob` or by `path`");
    }
    if !h.parsed {
        // Whatever else may be wrong depends on the header.
        return None;
    }
    if h.bundle && obj.contains_key("blob") && !obj.contains_key("path") {
        f.add(number, "invalid", "every line of a bundle gives the file's `path` in the bundle");
    }
    if !h.bundle && obj.contains_key("blob") && obj.contains_key("path") {
        f.add(number, "invalid", "outside a bundle, a line gives `blob` or `path`, not both");
    }
    if h.manifest.is_none() && (obj.contains_key("record") || obj.contains_key("entry")) {
        f.add(number, "invalid", "`record` and `entry` refer to a manifest, and the statement names none");
    }
    (f.total == before).then_some((line, value))
}

/// What path resolution reads of a current occurrence: its own columns and
/// the opened observation of the read that verified it.
struct Seen {
    kind: Option<String>,
    content: String,
    content_blob: Option<i64>,
    verified_blob: Option<i64>,
    verified_read: Option<i64>,
    /// Inode, size, modification and change time, as last observed.
    now: [Option<i64>; 4],
    issue: Option<String>,
    meta_issue: Option<String>,
    last_obs: i64,
    last_seq: i64,
    /// The same, as the verifying read opened the file.
    then: [Option<i64>; 4],
}

/// The columns of `Seen`, from `SEEN_FROM`.
const SEEN_COLUMNS: &str = "o.kind, o.content, o.content_blob_id, o.verified_blob_id, o.verified_read_id,
        o.ino, o.size, o.mtime_ns, o.ctime_ns, o.issue, o.meta_issue, o.last_obs_id, o.last_seq,
        v.ino, v.size, v.mtime_ns, v.ctime_ns";
const SEEN_FROM: &str = "FROM occurrences o JOIN locations l ON l.id = o.location_id
        LEFT JOIN reads r ON r.id = o.verified_read_id
        LEFT JOIN observations v ON v.id = r.opened_obs_id";

/// A `Seen` from `SEEN_COLUMNS`, which start at column `at`.
fn seen(r: &rusqlite::Row, at: usize) -> rusqlite::Result<Seen> {
    Ok(Seen {
        kind: r.get(at)?,
        content: r.get(at + 1)?,
        content_blob: r.get(at + 2)?,
        verified_blob: r.get(at + 3)?,
        verified_read: r.get(at + 4)?,
        now: [r.get(at + 5)?, r.get(at + 6)?, r.get(at + 7)?, r.get(at + 8)?],
        issue: r.get(at + 9)?,
        meta_issue: r.get(at + 10)?,
        last_obs: r.get(at + 11)?,
        last_seq: r.get(at + 12)?,
        then: [r.get(at + 13)?, r.get(at + 14)?, r.get(at + 15)?, r.get(at + 16)?],
    })
}

/// Resolve a `path` line from the occurrence projection (§12.2, "Naming a
/// file by path"). `Err` carries the reason and a message.
fn resolve(
    conn: &Connection,
    epoch: Option<i64>,
    path: &[u8],
    observed_since: Option<i64>,
) -> Result<std::result::Result<Resolved, (&'static str, String)>> {
    let shown = pathenc::encode(path);
    let row = match epoch {
        None => None,
        Some(epoch) => conn
            .prepare_cached(&format!(
                "SELECT {SEEN_COLUMNS} {SEEN_FROM} WHERE l.path = ?1 AND o.epoch_id = ?2 AND o.ended_seq IS NULL"
            ))?
            .query_row(params![path, epoch], |r| seen(r, 0))
            .optional()?,
    };
    let Some(s) = row else {
        return Ok(Err(("location_unknown", format!("there is no current occurrence at {shown}"))));
    };
    Ok(judge(&shown, s, observed_since))
}

/// Whether a `path` line naming root-relative `path` would resolve now,
/// with no `observed_since`.
pub(crate) fn resolves(conn: &Connection, epoch: i64, path: &[u8]) -> Result<bool> {
    Ok(resolve(conn, Some(epoch), path, None)?.is_ok())
}

/// The rules of §12.2 for the current occurrence at `shown`, in order: the
/// first that fails gives the reason.
fn judge(shown: &str, s: Seen, observed_since: Option<i64>) -> std::result::Result<Resolved, (&'static str, String)> {
    let Seen {
        kind,
        content,
        content_blob,
        verified_blob,
        verified_read,
        now,
        issue,
        meta_issue,
        last_obs,
        last_seq,
        then,
    } = s;
    if kind.as_deref() != Some("file") {
        let what = kind.map(|k| format!("a {k}")).unwrap_or_else(|| "of unknown type".into());
        return Err(("location_unknown", format!("{shown} is {what}, not a regular file")));
    }
    let (Some(blob), Some(read)) = (verified_blob, verified_read) else {
        return Err(("occurrence_unidentified", format!("the file at {shown} was never verified")));
    };
    if content == "changed" && content_blob == Some(blob) {
        return Err((
            "content_contradicted",
            format!("a later comparison at {shown} ruled out the Blob verified there"),
        ));
    }
    if now != then || content != "verified" || content_blob != Some(blob) {
        let what = ["inode", "size", "modification time", "change time"]
            .iter()
            .zip(now.iter().zip(then.iter()))
            .find(|(_, (a, b))| a != b)
            .map(|(w, _)| *w);
        let message = match what {
            Some(w) => format!("the {w} of {shown} differs from the read that verified it"),
            None => format!("later content evidence at {shown} is about other content than the verified Blob"),
        };
        return Err(("modified_since_verification", message));
    }
    if let Some(i) = issue.or(meta_issue) {
        return Err(("evidence_unresolved", format!("a later read or observation of {shown} failed: {i}")));
    }
    if let Some(since) = observed_since
        && last_seq < since
    {
        return Err((
            "observation_too_old",
            format!("{shown} was last observed in publication {last_seq}, before {since}"),
        ));
    }
    Ok(Resolved { blob, read, obs: last_obs })
}

fn blob_row(conn: &Connection, public_id: &str) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT id FROM blobs WHERE public_id = ?1")?
        .query_row([public_id], |r| r.get(0))
        .optional()?)
}

/// Validate, resolve, and record a statement given as JSON Lines.
pub fn submit(conn: &Connection, text: &str) -> Result<Submission> {
    submit_as(conn, text, None)
}

/// `submit`, recording `provenance` (an accepted suggestion's) with the
/// statement's operation.
pub(crate) fn submit_as(conn: &Connection, text: &str, provenance: Option<i64>) -> Result<Submission> {
    let tx = crate::catalog::atomic(conn)?;
    let mut f = Failures::default();
    let mut given = GivenPaths::new();
    let mut lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    if lines.len() > 1 && lines.last() == Some(&"") {
        lines.pop();
    }
    if lines.iter().all(|l| l.trim().is_empty()) {
        f.add(1, "invalid", "the statement is empty: it starts with a header line");
        return Ok(Submission::Rejected(f.into_rejection(&given)));
    }
    let h = parse_header(lines[0], &mut f);
    if lines.len() == 1 {
        f.add(1, "invalid", "the statement has no lines after the header");
    }

    // The header's references.
    let mut manifest: Option<(i64, i64)> = None;
    if let Some(m) = &h.manifest {
        let row: Option<(i64, i64)> = tx
            .query_row("SELECT id, record_count FROM manifests WHERE public_id = ?1", [m], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        match row {
            Some(found) => manifest = Some(found),
            None => f.add(1, "unknown_manifest", format!("no manifest {m} exists")),
        }
    }
    let mut replaces: Option<i64> = None;
    if let Some(r) = &h.replaces {
        let row: Option<(i64, Option<i64>, Option<String>)> = tx
            .query_row(
                "SELECT s.id, s.withdrawn_at, (SELECT n.public_id FROM link_statements n WHERE n.replaces_statement_id = s.id)
                 FROM link_statements s WHERE s.public_id = ?1",
                [r],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        match row {
            None => f.add(1, "unknown_statement", format!("no statement {r} exists")),
            Some((_, Some(_), _)) => f.add(1, "not_current", format!("{r} was withdrawn; only a current statement can be replaced")),
            Some((_, _, Some(by))) => f.add(1, "not_current", format!("{r} was already superseded by {by}")),
            Some((id, None, None)) => replaces = Some(id),
        }
    }

    // Each line on its own, then across lines.
    let mut parsed: Vec<Line> = Vec::new();
    let mut seen_lines: HashMap<String, usize> = HashMap::new();
    let mut seen_paths: HashMap<Vec<u8>, usize> = HashMap::new();
    for (i, text) in lines.iter().enumerate().skip(1) {
        let number = i + 1;
        let Some((line, value)) = parse_line(number, text, &h, &mut f, &mut given) else { continue };
        if let Some(first) = seen_lines.insert(value.to_string(), number) {
            f.add(number, "invalid", format!("a duplicate of line {first}"));
            seen_lines.insert(value.to_string(), first);
            continue;
        }
        if h.bundle
            && let Some(p) = &line.path
            && let Some(first) = seen_paths.insert(p.clone(), number)
        {
            f.add(number, "invalid", format!("the path {} is also on line {first}; paths in a bundle are unique", pathenc::encode(p)));
            seen_paths.insert(p.clone(), first);
            continue;
        }
        parsed.push(line);
    }
    // A bundle's files are files: none lies below another one.
    if h.bundle {
        let mut nested = HashSet::new();
        for line in &parsed {
            let Some(p) = &line.path else { continue };
            let mut below = p.as_slice();
            while let Some(parent) = pathenc::parent(below).filter(|x| !x.is_empty()) {
                if let Some(&other) = seen_paths.get(parent) {
                    let later = line.number.max(other);
                    f.add(
                        later,
                        "invalid",
                        format!(
                            "the path {} on line {} lies below the path {} on line {}, a file of the bundle",
                            pathenc::encode(p),
                            line.number,
                            pathenc::encode(parent),
                            other
                        ),
                    );
                    nested.insert(later);
                    break;
                }
                below = parent;
            }
        }
        parsed.retain(|l| !nested.contains(&l.number));
    }
    // Records and entries, in the manifest as it is.
    if let Some((manifest_row, records)) = manifest {
        check_entries(&tx, manifest_row, records, &parsed, &mut f)?;
    }
    let unresolved_paths: Vec<usize> = parsed.iter().filter(|l| l.blob.is_none()).map(|l| l.number).collect();
    if h.bundle && h.base.is_none() && h.base_valid && !unresolved_paths.is_empty() {
        let shown: Vec<String> = unresolved_paths.iter().map(|n| n.to_string()).collect();
        f.add(
            1,
            "invalid",
            format!("a bundle needs a `base` to resolve lines without `blob` (lines {})", shown.join(", ")),
        );
    }

    // Name the Blobs, resolving paths from the projection.
    let epoch: Option<i64> = tx.query_row("SELECT max(id) FROM epochs", [], |r| r.get(0))?;
    let evaluated: i64 = tx.query_row("SELECT coalesce(max(publication_seq), 0) FROM scans", [], |r| r.get(0))?;
    let mut links = Vec::with_capacity(parsed.len());
    let mut resolved_any = false;
    for line in &parsed {
        let link = match (&line.blob, &line.path) {
            (Some(b), path) => match blob_row(&tx, b)? {
                Some(id) => Some(Link {
                    blob: id,
                    relative_path: path.clone().filter(|_| h.bundle),
                    record: line.record,
                    entry: line.entry.clone(),
                    role: line.role.clone(),
                    resolved: None,
                }),
                None => {
                    f.add(line.number, "unknown_blob", format!("no Blob {b} is known"));
                    None
                }
            },
            (None, Some(path)) => {
                if !h.base_valid || (h.bundle && h.base.is_none()) {
                    continue; // reported on the header
                }
                let full = pathenc::join(h.base.as_deref().unwrap_or_default(), path);
                resolved_any = true;
                match resolve(&tx, epoch, &full, h.observed_since)? {
                    Ok(r) => {
                        Some(Link {
                            blob: r.blob,
                            relative_path: h.bundle.then(|| path.clone()),
                            record: line.record,
                            entry: line.entry.clone(),
                            role: line.role.clone(),
                            resolved: Some(r),
                        })
                    }
                    Err((reason, message)) => {
                        f.add(line.number, reason, message);
                        None
                    }
                }
            }
            (None, None) => unreachable!("validated"),
        };
        links.extend(link);
    }
    if !f.is_empty() {
        return Ok(Submission::Rejected(f.into_rejection(&given)));
    }

    // Accepted: the statement, its links, and its operation, together.
    let submitter = h.submitter.expect("validated");
    let public = new_public_id("stmt");
    let replaces_public = h.replaces.clone();
    let base_text = h.base.as_deref().map(pathenc::encode);
    let evaluated_seq = resolved_any.then_some(evaluated);
    let kind = if h.bundle { "bundle" } else { "statement" };
    let mut summary = format!(
        "Declared {kind} {public} with {} link{}",
        links.len(),
        if links.len() == 1 { "" } else { "s" }
    );
    if let Some(b) = &base_text {
        summary.push_str(&format!(" at {}", if b.is_empty() { "the root" } else { b }));
    }
    if let Some(r) = &replaces_public {
        summary.push_str(&format!(", replacing {r}"));
    }
    let mut changes = vec![json!({
        "entity": public,
        "before": null,
        "after": {
            "bundle": h.bundle,
            "manifest": h.manifest,
            "submitter": submitter,
            "base": base_text,
            "observed_since": h.observed_since,
            "evaluated_seq": evaluated_seq,
            "links": links.len(),
            "replaces": replaces_public,
        },
    })];
    if let Some(r) = &replaces_public {
        changes.push(json!({
            "entity": r,
            "before": {"status": "current"},
            "after": {"status": "superseded", "superseded_by": public},
        }));
    }
    let (op_row, op) = semantic::record_op_row(&tx, "submit_link_statement", &summary, Value::Array(changes), provenance)?;
    tx.execute(
        "INSERT INTO link_statements (public_id, manifest_id, semantic_op_id, submitter_name, submitter_version,
                                      submitter_configuration, is_bundle, base, observed_since, evaluated_seq,
                                      replaces_statement_id, created_at)
         VALUES (?1, ?12, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            public,
            op_row,
            submitter.name,
            submitter.version,
            submitter.configuration,
            h.bundle,
            h.base,
            h.observed_since,
            evaluated_seq,
            replaces,
            now_ms(),
            manifest.map(|m| m.0)
        ],
    )?;
    let statement = tx.last_insert_rowid();
    for (ordinal, l) in links.iter().enumerate() {
        tx.execute(
            "INSERT INTO manifest_links (statement_id, ordinal, blob_id, record_ordinal, entry_path, role,
                                         relative_path, verified_by_read_id, resolved_obs_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                statement,
                ordinal as i64,
                l.blob,
                l.record,
                l.entry,
                l.role,
                l.relative_path,
                l.resolved.map(|r| r.read),
                l.resolved.map(|r| r.obs)
            ],
        )?;
    }
    tx.commit()?;
    Ok(Submission::Accepted(Accepted {
        id: public,
        op,
        bundle: h.bundle,
        links: links.len(),
        evaluated_seq,
        replaces: replaces_public,
    }))
}

/// §12.2's rules for `record` and `entry` in the statement's manifest, row
/// `manifest` with `records` records: a named record exists; `entry`
/// without `record` is in the only record; a named entry resolves in the
/// actual record, which it does when the path names an element of it, a
/// JSON `null` included (SQLite's `json_type` is not NULL).
fn check_entries(conn: &Connection, manifest: i64, records: i64, lines: &[Line], f: &mut Failures) -> Result<()> {
    let mut entries: HashMap<i64, Vec<(usize, &str)>> = HashMap::new();
    for line in lines {
        let record = match (line.record, &line.entry) {
            (Some(r), _) if r >= records => {
                let have = if records == 1 { "1 record".into() } else { format!("{records} records") };
                f.add(line.number, "unknown_record", format!("the manifest has {have}, numbered from 0; record {r} does not exist"));
                continue;
            }
            (Some(r), _) => r,
            (None, Some(_)) if records == 1 => 0,
            (None, Some(_)) if records == 0 => {
                f.add(line.number, "unknown_record", "the manifest has no records, so `entry` names nothing");
                continue;
            }
            (None, Some(_)) => {
                f.add(
                    line.number,
                    "invalid",
                    format!("`entry` without `record` names an entry of a manifest's only record; this one has {records}"),
                );
                continue;
            }
            (None, None) => continue,
        };
        if let Some(e) = &line.entry {
            entries.entry(record).or_default().push((line.number, e));
        }
    }
    for (record, wanted) in entries {
        let paths: Vec<&str> = wanted.iter().map(|w| w.1).collect();
        let found = manifest::lookup(conn, manifest, record, &paths, false)?.unwrap_or_default();
        for ((number, entry), named) in wanted.iter().zip(found) {
            if !named.exists {
                f.add(*number, "entry_unresolved", format!("{entry} names nothing in record {record}"));
            }
        }
    }
    Ok(())
}

/// Withdraw a current statement (§12.2, "Corrections"): its links stop
/// being current, and it stays stored. Withdrawing it again changes nothing
/// and logs nothing; a superseded statement cannot be withdrawn.
pub fn withdraw(conn: &Connection, id: &str) -> Result<()> {
    let tx = crate::catalog::atomic(conn)?;
    let (row, withdrawn, replaced_by, bundle): (i64, Option<i64>, Option<String>, bool) = tx
        .query_row(
            "SELECT s.id, s.withdrawn_at,
                    (SELECT n.public_id FROM link_statements n WHERE n.replaces_statement_id = s.id), s.is_bundle
             FROM link_statements s WHERE s.public_id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .ok_or_else(|| Error::NotFound(id.to_string()))?;
    if withdrawn.is_some() {
        return Ok(());
    }
    if let Some(by) = replaced_by {
        return Err(Error::Conflict(format!(
            "{id} was superseded by {by} and is no longer current; withdraw {by} instead"
        )));
    }
    let kind = if bundle { "bundle" } else { "statement" };
    semantic::record_op_row(
        &tx,
        "withdraw_link_statement",
        &format!("Withdrew {kind} {id}"),
        json!([{"entity": id, "before": {"status": "current"}, "after": {"status": "withdrawn"}}]),
        None,
    )?;
    tx.execute("UPDATE link_statements SET withdrawn_at = ?2 WHERE id = ?1", params![row, now_ms()])?;
    tx.commit()?;
    Ok(())
}

// ----- views ---------------------------------------------------------------

/// A statement, as listed.
#[derive(Serialize, Clone, Debug)]
pub struct StatementView {
    pub id: String,
    pub bundle: bool,
    pub manifest: Option<String>,
    pub submitter: Submitter,
    /// The header's `base`, in the text form.
    pub base: Option<String>,
    pub observed_since: Option<i64>,
    /// The publication sequence its paths were resolved against; null when
    /// every line named its Blob.
    pub evaluated_seq: Option<i64>,
    pub replaces: Option<String>,
    pub replaced_by: Option<String>,
    /// `current`, `superseded`, or `withdrawn`.
    pub status: String,
    pub created_at: i64,
    pub withdrawn_at: Option<i64>,
    /// Number of links.
    pub links: i64,
    /// The semantic operation that accepted it.
    pub op: String,
    /// A bundle's latest check at each base where it was checked, by base.
    pub checks: Vec<crate::bundles::CheckSummary>,
}

/// One link of a statement.
#[derive(Serialize, Clone, Debug)]
pub struct LineView {
    pub ordinal: i64,
    pub blob: String,
    /// A bundle's path of the file, relative to wherever the bundle is.
    pub path: Option<String>,
    pub role: Option<String>,
    pub record: Option<i64>,
    pub entry: Option<String>,
    /// The JSON value the line names in the manifest: its entry, or
    /// without one its record; null when it names neither, or when the
    /// value is larger than `manifest::VALUE_LIMIT` (`value_omitted`).
    pub value: Option<Box<RawValue>>,
    pub value_omitted: bool,
    /// For a line resolved from a path: the scan of the read that verified
    /// its Blob, and of the observation that showed the file unchanged.
    pub verified_in_scan: Option<i64>,
    pub observed_in_scan: Option<i64>,
    /// Root-relative paths of the current files, at the line's path under
    /// each base where the bundle was declared or checked, whose content
    /// evidence is the line's Blob, verified or plausible.
    pub files: Vec<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct StatementDetail {
    #[serde(flatten)]
    pub statement: StatementView,
    pub lines: Vec<LineView>,
}

const STATEMENT_SELECT: &str = "SELECT s.id, s.public_id, s.is_bundle, s.submitter_name, s.submitter_version,
        s.submitter_configuration, s.base, s.observed_since, s.evaluated_seq, p.public_id,
        (SELECT n.public_id FROM link_statements n WHERE n.replaces_statement_id = s.id),
        s.created_at, s.withdrawn_at, (SELECT count(*) FROM manifest_links k WHERE k.statement_id = s.id),
        o.public_id, m.public_id
    FROM link_statements s JOIN semantic_ops o ON o.id = s.semantic_op_id
    LEFT JOIN link_statements p ON p.id = s.replaces_statement_id
    LEFT JOIN manifests m ON m.id = s.manifest_id";

fn statement_row(r: &rusqlite::Row) -> rusqlite::Result<(i64, StatementView)> {
    let replaced_by: Option<String> = r.get(10)?;
    let withdrawn_at: Option<i64> = r.get(12)?;
    let status = match (&replaced_by, withdrawn_at) {
        (_, Some(_)) => "withdrawn",
        (Some(_), None) => "superseded",
        (None, None) => "current",
    };
    Ok((
        r.get(0)?,
        StatementView {
            id: r.get(1)?,
            bundle: r.get(2)?,
            manifest: r.get(15)?,
            submitter: Submitter {
                name: r.get(3)?,
                version: r.get(4)?,
                configuration: r.get(5)?,
            },
            base: r.get::<_, Option<Vec<u8>>>(6)?.map(|b| pathenc::encode(&b)),
            observed_since: r.get(7)?,
            evaluated_seq: r.get(8)?,
            replaces: r.get(9)?,
            replaced_by,
            status: status.into(),
            created_at: r.get(11)?,
            withdrawn_at,
            links: r.get(13)?,
            op: r.get(14)?,
            checks: Vec::new(),
        },
    ))
}

/// A statement is current when it is neither superseded nor withdrawn.
const CURRENT: &str = "s.withdrawn_at IS NULL
    AND NOT EXISTS (SELECT 1 FROM link_statements n WHERE n.replaces_statement_id = s.id)";

/// Current statements, or with `history` every statement, newest first,
/// each with its latest check at each base; with `manifest` (a public ID),
/// only those that name that manifest, which must exist.
pub fn list(conn: &Connection, history: bool, manifest: Option<&str>) -> Result<Vec<StatementView>> {
    let cond = if history { "1" } else { CURRENT };
    let manifest: Option<i64> = match manifest {
        None => None,
        Some(m) => Some(
            conn.query_row("SELECT id FROM manifests WHERE public_id = ?1", [m], |r| r.get(0))
                .optional()?
                .ok_or_else(|| Error::NotFound(m.to_string()))?,
        ),
    };
    let mut stmt = conn.prepare(&format!(
        "{STATEMENT_SELECT} WHERE {cond} AND (?1 IS NULL OR s.manifest_id = ?1) ORDER BY s.id DESC"
    ))?;
    let rows: Vec<(i64, StatementView)> = stmt.query_map([manifest], statement_row)?.collect::<rusqlite::Result<_>>()?;
    rows.into_iter()
        .map(|(row, mut v)| {
            v.checks = crate::bundles::latest_checks(conn, row)?;
            Ok(v)
        })
        .collect()
}

/// The row ID and view of a statement.
pub(crate) fn statement(conn: &Connection, id: &str) -> Result<(i64, StatementView)> {
    conn.query_row(&format!("{STATEMENT_SELECT} WHERE s.public_id = ?1"), [id], statement_row)
        .optional()?
        .ok_or_else(|| Error::NotFound(id.to_string()))
}

/// A statement with its links, in line order, and its latest checks.
pub fn detail(conn: &Connection, id: &str) -> Result<StatementDetail> {
    let (row, mut statement) = statement(conn, id)?;
    let mut stmt = conn.prepare(
        "SELECT k.ordinal, b.public_id, k.relative_path, k.role, k.record_ordinal, k.entry_path, r.scan_id, o.scan_id
         FROM manifest_links k JOIN blobs b ON b.id = k.blob_id
         LEFT JOIN reads r ON r.id = k.verified_by_read_id LEFT JOIN observations o ON o.id = k.resolved_obs_id
         WHERE k.statement_id = ?1 ORDER BY k.ordinal",
    )?;
    let mut lines: Vec<LineView> = stmt
        .query_map([row], |r| {
            Ok(LineView {
                ordinal: r.get(0)?,
                blob: r.get(1)?,
                path: r.get::<_, Option<Vec<u8>>>(2)?.map(|p| pathenc::encode(&p)),
                role: r.get(3)?,
                record: r.get(4)?,
                entry: r.get(5)?,
                value: None,
                value_omitted: false,
                verified_in_scan: r.get(6)?,
                observed_in_scan: r.get(7)?,
                files: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let manifest: Option<i64> = conn.query_row("SELECT manifest_id FROM link_statements WHERE id = ?1", [row], |r| r.get(0))?;
    if let Some(m) = manifest {
        let (at, keys): (Vec<usize>, Vec<manifest::Key>) = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.record.is_some() || l.entry.is_some())
            .map(|(i, l)| (i, (m, l.record.unwrap_or(0), l.entry.as_deref())))
            .unzip();
        let found = manifest::values(conn, &keys)?;
        for (i, v) in at.into_iter().zip(found) {
            (lines[i].value, lines[i].value_omitted) = (v.value, v.omitted);
        }
    }
    statement.checks = crate::bundles::latest_checks(conn, row)?;
    // The files that hold each line's Blob where the bundle occurs: at the
    // line's path under its declared base and every base it was checked at,
    // but for one whose latest check was dismissed.
    let dismissed: Vec<&str> = statement.checks.iter().filter(|c| c.dismissed).map(|c| c.base.as_str()).collect();
    let mut bases: Vec<Vec<u8>> = statement
        .checks
        .iter()
        .filter(|c| !c.dismissed)
        .map(|c| pathenc::decode_relative(&c.base))
        .collect::<Result<_>>()?;
    if let Some(b) = statement.base.as_deref().filter(|b| !dismissed.contains(b)) {
        bases.push(pathenc::decode_relative(b)?);
    }
    bases.sort();
    bases.dedup();
    let epoch: Option<i64> = conn.query_row("SELECT max(id) FROM epochs", [], |r| r.get(0))?;
    let mut held = conn.prepare_cached(
        "SELECT k.ordinal, l.path FROM manifest_links k
         JOIN locations l ON l.path = CAST(CASE WHEN length(?2) = 0 THEN k.relative_path
                                               ELSE ?2 || X'2F' || k.relative_path END AS BLOB)
         JOIN occurrences o ON o.location_id = l.id
         WHERE k.statement_id = ?1 AND k.relative_path IS NOT NULL AND o.epoch_id = ?3 AND o.ended_seq IS NULL
           AND o.content_blob_id = k.blob_id AND o.content IN ('verified', 'plausible')",
    )?;
    for base in &bases {
        let rows = held.query_map(params![row, base, epoch], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
        for found in rows {
            let (ordinal, path) = found?;
            if let Some(line) = lines.get_mut(ordinal as usize).filter(|l| l.ordinal == ordinal) {
                line.files.push(pathenc::encode(&path));
            }
        }
    }
    Ok(StatementDetail { statement, lines })
}

/// A current link of a Blob, with its statement (§12.2, "Scope").
#[derive(Serialize, Clone, Debug)]
pub struct LinkView {
    pub statement: String,
    pub bundle: bool,
    pub manifest: Option<String>,
    pub submitter: Submitter,
    pub base: Option<String>,
    pub ordinal: i64,
    pub path: Option<String>,
    pub role: Option<String>,
    pub record: Option<i64>,
    pub entry: Option<String>,
    /// The JSON value the link names in the manifest: its entry, or
    /// without one its record; null when it names neither, or when the
    /// value is larger than `manifest::VALUE_LIMIT` (`value_omitted`).
    pub value: Option<Box<RawValue>>,
    pub value_omitted: bool,
}

/// A link and what locates it: its statement's row ID, `base`, and the
/// link's relative path.
struct Placed {
    statement: i64,
    /// Its statement's manifest's row.
    manifest: Option<i64>,
    base: Option<Vec<u8>>,
    path: Option<Vec<u8>>,
    view: LinkView,
}

fn current_links(conn: &Connection, blob: i64) -> Result<Vec<Placed>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT s.public_id, s.is_bundle, s.submitter_name, s.submitter_version, s.submitter_configuration, s.base,
                k.ordinal, k.relative_path, k.role, k.record_ordinal, k.entry_path, s.id, s.manifest_id, m.public_id
         FROM manifest_links k JOIN link_statements s ON s.id = k.statement_id
         LEFT JOIN manifests m ON m.id = s.manifest_id
         WHERE k.blob_id = ?1 AND {CURRENT} ORDER BY s.id, k.ordinal"
    ))?;
    let rows = stmt.query_map([blob], |r| {
        let base: Option<Vec<u8>> = r.get(5)?;
        let path: Option<Vec<u8>> = r.get(7)?;
        Ok(Placed {
            statement: r.get(11)?,
            manifest: r.get(12)?,
            view: LinkView {
                statement: r.get(0)?,
                bundle: r.get(1)?,
                manifest: r.get(13)?,
                submitter: Submitter {
                    name: r.get(2)?,
                    version: r.get(3)?,
                    configuration: r.get(4)?,
                },
                base: base.as_deref().map(pathenc::encode),
                ordinal: r.get(6)?,
                path: path.as_deref().map(pathenc::encode),
                role: r.get(8)?,
                record: r.get(9)?,
                entry: r.get(10)?,
                value: None,
                value_omitted: false,
            },
            base,
            path,
        })
    })?;
    let mut placed: Vec<Placed> = rows.collect::<rusqlite::Result<_>>()?;
    // What each names in its manifest, one query per record.
    let (at, keys): (Vec<usize>, Vec<manifest::Key>) = placed
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let v = &p.view;
            let m = p.manifest.filter(|_| v.record.is_some() || v.entry.is_some())?;
            Some((i, (m, v.record.unwrap_or(0), v.entry.as_deref())))
        })
        .unzip();
    let found = manifest::values(conn, &keys)?;
    for (i, v) in at.into_iter().zip(found) {
        (placed[i].view.value, placed[i].view.value_omitted) = (v.value, v.omitted);
    }
    Ok(placed)
}

/// Every current link of a Blob (a row ID), by statement and line.
pub fn links_of_blob(conn: &Connection, blob: i64) -> Result<Vec<LinkView>> {
    Ok(current_links(conn, blob)?.into_iter().map(|p| p.view).collect())
}

/// A current link to a manifest's record, or to the manifest as a whole,
/// with the files that hold its Blob: what a manifest's view shows.
#[derive(Serialize, Clone, Debug)]
pub struct RecordLink {
    pub statement: String,
    pub bundle: bool,
    /// Its line among the statement's links, from 0.
    pub ordinal: i64,
    pub blob: String,
    /// In a bundle, the file's path in the bundle.
    pub path: Option<String>,
    pub entry: Option<String>,
    pub role: Option<String>,
    /// Current paths where its Blob is verified or plausible.
    pub paths: Vec<String>,
}

/// Links listed per record, and to a manifest as a whole, at most.
pub const RECORD_LINKS_LIMIT: usize = 100;

/// Links found, at most `RECORD_LINKS_LIMIT` of them, and how many there are.
pub type SomeLinks = (Vec<RecordLink>, usize);

/// The current links of manifest row `manifest` that name one of the
/// records `ordinals`, by record: a line with that `record`, or, in a
/// manifest's only record, a line with `entry` alone. Each record gets its
/// first links by statement and line, and their count.
pub fn record_links(conn: &Connection, manifest: i64, ordinals: &[i64]) -> Result<HashMap<i64, SomeLinks>> {
    let mut out: HashMap<i64, SomeLinks> = HashMap::new();
    if ordinals.is_empty() {
        return Ok(out);
    }
    let wanted = serde_json::to_string(ordinals)?;
    let rows = linked(
        conn,
        "(k.record_ordinal IN (SELECT value FROM json_each(?2))
          OR (k.record_ordinal IS NULL AND k.entry_path IS NOT NULL AND 0 IN (SELECT value FROM json_each(?2))))",
        &[&manifest, &wanted],
    )?;
    for (record, blob, mut link) in rows {
        let (list, total) = out.entry(record).or_default();
        *total += 1;
        if list.len() < RECORD_LINKS_LIMIT {
            link.paths = crate::semantic::current_paths(conn, blob)?;
            list.push(link);
        }
    }
    Ok(out)
}

/// The current links of manifest row `manifest` to the manifest as a
/// whole (neither `record` nor `entry`): the first by statement and line,
/// and their count.
pub fn whole_links(conn: &Connection, manifest: i64) -> Result<SomeLinks> {
    let rows = linked(conn, "k.record_ordinal IS NULL AND k.entry_path IS NULL", &[&manifest])?;
    let total = rows.len();
    let mut list = Vec::new();
    for (_, blob, mut link) in rows.into_iter().take(RECORD_LINKS_LIMIT) {
        link.paths = crate::semantic::current_paths(conn, blob)?;
        list.push(link);
    }
    Ok((list, total))
}

/// The current links of the manifest row `?1` that pass `cond`, each with
/// the record it names (0 for none) and its Blob's row, by statement and
/// line, without their paths.
fn linked(conn: &Connection, cond: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<(i64, i64, RecordLink)>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT coalesce(k.record_ordinal, 0), k.blob_id, s.public_id, s.is_bundle, k.ordinal, b.public_id,
                k.relative_path, k.entry_path, k.role
         FROM link_statements s JOIN manifest_links k ON k.statement_id = s.id JOIN blobs b ON b.id = k.blob_id
         WHERE s.manifest_id = ?1 AND {CURRENT} AND {cond}
         ORDER BY s.id, k.ordinal"
    ))?;
    let rows = stmt.query_map(args, |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            RecordLink {
                statement: r.get(2)?,
                bundle: r.get(3)?,
                ordinal: r.get(4)?,
                blob: r.get(5)?,
                path: r.get::<_, Option<Vec<u8>>>(6)?.map(|p| pathenc::encode(&p)),
                entry: r.get(7)?,
                role: r.get(8)?,
                paths: Vec::new(),
            },
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A current link of the Blob a file holds, as the file's view shows it.
#[derive(Serialize, Clone, Debug)]
pub struct LocatedLink {
    #[serde(flatten)]
    pub link: LinkView,
    /// The link belongs to a bundle that occurs at the file's Location
    /// (§12.2, "Scope"): the file sits at the link's path under a base
    /// directory where the bundle was declared or has been checked.
    pub applies: bool,
    /// That base, when `applies`.
    pub bundle_base: Option<String>,
    /// The bundle's latest check at that base, if any.
    pub check: Option<crate::bundles::CheckSummary>,
}

/// The base directory under which `path` sits at the relative path `rel`.
fn base_of(path: &[u8], rel: &[u8]) -> Option<Vec<u8>> {
    if path == rel {
        return Some(Vec::new());
    }
    let cut = path.len().checked_sub(rel.len() + 1)?;
    (path.ends_with(rel) && path[cut] == b'/').then(|| path[..cut].to_vec())
}

/// The current links of Blob `blob`, held by the file at root-relative
/// `path`, with those of a bundle that occurs there marked.
pub fn links_at(conn: &Connection, path: &[u8], blob: i64) -> Result<Vec<LocatedLink>> {
    let mut out = Vec::new();
    for p in current_links(conn, blob)? {
        let mut located = LocatedLink {
            link: p.view,
            applies: false,
            bundle_base: None,
            check: None,
        };
        if let Some(base) = p.path.as_deref().and_then(|rel| base_of(path, rel)) {
            let check = crate::bundles::latest_check_at(conn, p.statement, &base)?;
            // A dismissed check: the user asked not to show the bundle here.
            if check.as_ref().is_some_and(|c| c.dismissed) {
                out.push(located);
                continue;
            }
            if check.is_some() || p.base.as_deref() == Some(base.as_slice()) {
                located.applies = true;
                located.bundle_base = Some(pathenc::encode(&base));
                located.check = check;
            }
        }
        out.push(located);
    }
    Ok(out)
}

// ----- the files a statement could name -----------------------------------

/// Files listed by `files_below` at most, unless asked for fewer.
pub const FILES_LIMIT: usize = 100_000;
/// Directories listed in `FilesBelow::incomplete` at most.
const INCOMPLETE_LIMIT: usize = 1_000;

/// A current file below a directory, and whether a `path` line naming it
/// would resolve now.
#[derive(Serialize, Clone, Debug)]
pub struct FileBelow {
    /// Relative to the directory: the line's `path` with the directory as
    /// `base`.
    pub path: String,
    /// Null when the path resolves; else the reason it would fail
    /// (§12.2), as a rejected statement gives it.
    pub reason: Option<String>,
    pub message: Option<String>,
}

/// A directory at or below the one asked about whose contents the catalog
/// has not established.
#[derive(Serialize, Clone, Debug)]
pub struct IncompleteDir {
    /// Relative to the directory asked about; `""` for itself.
    pub path: String,
    /// `unlisted`, `stale`, or `boundary`, as entry statuses.
    pub status: String,
    /// Why its last listing attempt failed, if one did: a scan may not
    /// help until that is fixed.
    pub issue: Option<String>,
}

/// Every current file below a directory, by path, with whether each would
/// resolve: what declaring the directory a bundle would submit.
#[derive(Serialize, Clone, Debug)]
pub struct FilesBelow {
    pub path: String,
    /// At most the limit asked for, by path (bytewise).
    pub files: Vec<FileBelow>,
    /// All current files below, listed or not.
    pub total: usize,
    /// Of them, those that would not resolve.
    pub unresolved: usize,
    /// `files` holds fewer than `total`.
    pub truncated: bool,
    /// Current entries below that are neither files nor directories, or of
    /// unknown type: a statement of the files would not name them.
    pub others: usize,
    /// The directory itself and directories below whose contents are not
    /// established, by path: files there may be missing from `files`.
    pub incomplete: Vec<IncompleteDir>,
    pub incomplete_total: usize,
}

impl FilesBelow {
    /// Count a directory whose contents are not established.
    fn note_dir(&mut self, rel: &[u8], boundary: bool, unlisted: bool, stale: bool, issue: Option<String>) {
        let status = if boundary {
            "boundary"
        } else if unlisted {
            "unlisted"
        } else if stale {
            "stale"
        } else {
            return;
        };
        self.incomplete_total += 1;
        if self.incomplete.len() < INCOMPLETE_LIMIT {
            self.incomplete.push(IncompleteDir {
                path: pathenc::encode(rel),
                status: status.into(),
                issue,
            });
        }
    }
}

/// The current files below directory `path` (the text form), each judged
/// as a `path` line of a statement whose `base` is `path` would be, with no
/// `observed_since`. A path with no current directory is not found.
pub fn files_below(conn: &Connection, path: &str, limit: usize) -> Result<FilesBelow> {
    if !(1..=FILES_LIMIT).contains(&limit) {
        return Err(Error::Invalid(format!("`limit` must be from 1 to {FILES_LIMIT}")));
    }
    let base = pathenc::decode_relative(path)?;
    let epoch: Option<i64> = conn.query_row("SELECT max(id) FROM epochs", [], |r| r.get(0))?;
    #[allow(clippy::type_complexity)]
    let dir: Option<(Option<String>, bool, bool, bool, Option<String>)> = conn
        .query_row(
            "SELECT o.kind, o.boundary, o.listing_enum_id IS NULL, o.listing_stale, o.listing_issue
             FROM occurrences o JOIN locations l ON l.id = o.location_id
             WHERE l.path = ?1 AND o.epoch_id = ?2 AND o.ended_seq IS NULL",
            params![base, epoch],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let shown = pathenc::encode(&base);
    let Some((kind, boundary, unlisted, stale, issue)) = dir else {
        return Err(Error::NotFound(format!("current directory {shown:?}")));
    };
    if kind.as_deref() != Some("dir") {
        return Err(Error::Invalid(format!("{shown} is not a directory")));
    }
    let mut out = FilesBelow {
        path: shown,
        files: Vec::new(),
        total: 0,
        unresolved: 0,
        truncated: false,
        others: 0,
        incomplete: Vec::new(),
        incomplete_total: 0,
    };
    out.note_dir(b"", boundary, unlisted, stale, issue);
    // Below `base`: every path from `base/` up to, not including, `base0`
    // (`0` follows `/`), bytewise; below the root, every path but the root.
    let (lo, hi) = if base.is_empty() {
        (Vec::new(), None)
    } else {
        ([base.as_slice(), b"/"].concat(), Some([base.as_slice(), b"0"].concat()))
    };
    let skip = if base.is_empty() { 0 } else { base.len() + 1 };
    let mut stmt = conn.prepare(&format!(
        "SELECT l.path, o.boundary, o.listing_enum_id IS NULL, o.listing_stale, o.listing_issue, {SEEN_COLUMNS} {SEEN_FROM}
         WHERE o.epoch_id = ?1 AND o.ended_seq IS NULL AND l.path > ?2 AND (?3 IS NULL OR l.path < ?3)
         ORDER BY l.path"
    ))?;
    let mut rows = stmt.query(params![epoch, lo, hi])?;
    while let Some(r) = rows.next()? {
        let full: Vec<u8> = r.get(0)?;
        let rel = &full[skip..];
        let s = seen(r, 5)?;
        match s.kind.as_deref() {
            Some("dir") => out.note_dir(rel, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?),
            Some("file") => {
                out.total += 1;
                let verdict = judge(&pathenc::encode(&full), s, None).err();
                if verdict.is_some() {
                    out.unresolved += 1;
                }
                if out.files.len() < limit {
                    let (reason, message) = verdict.map(|(r, m)| (r.to_string(), m)).unzip();
                    out.files.push(FileBelow {
                        path: pathenc::encode(rel),
                        reason,
                        message,
                    });
                }
            }
            _ => out.others += 1,
        }
    }
    out.truncated = out.files.len() < out.total;
    Ok(out)
}
