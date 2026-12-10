//! Checking a bundle at a base directory (DESIGN.md §12.3, §13.1).
//!
//! A Check or Verify request over one base directory may name a bundle as
//! its comparison reference. The scanner then compares the file at each of
//! the bundle's relative paths under the base with the bundle's Blob for
//! that path, as for a file target that names its comparison Blob. When the
//! scan is published, the expected-tree report (`report.rs`) classifies
//! every path, and the bundle's state at the base follows from it:
//!
//! | State              | Condition                                                 |
//! | ------------------ | --------------------------------------------------------- |
//! | `intact`           | Every expected path is a verified match.                  |
//! | `plausibly_intact` | Every expected path matches, some of them only by sample. |
//! | `damaged`          | At least one expected path is changed or missing.         |
//! | `unresolved`       | Otherwise.                                                |
//!
//! Added files are reported beside the state and do not change it. The
//! check reads no manifest records, so it is the same with or without one.
//!
//! The result is a row of `bundle_checks`, a rebuildable view: it is a
//! function of the published scan's evidence and the immutable statement,
//! written in the publication transaction (`project::apply_scan`) and
//! recomputed by `project::rebuild`.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::report::{self, Expected, ReportCounts};
use crate::scan::{Operation, Target, TargetKind};
use crate::{Error, Result, pathenc};

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BundleState {
    Intact,
    PlausiblyIntact,
    Damaged,
    Unresolved,
}

impl BundleState {
    pub fn of(c: &ReportCounts) -> BundleState {
        if c.changed + c.missing > 0 {
            BundleState::Damaged
        } else if c.unresolved > 0 || c.expected == 0 {
            BundleState::Unresolved
        } else if c.sample_match > 0 {
            BundleState::PlausiblyIntact
        } else {
            BundleState::Intact
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            BundleState::Intact => "intact",
            BundleState::PlausiblyIntact => "plausibly_intact",
            BundleState::Damaged => "damaged",
            BundleState::Unresolved => "unresolved",
        }
    }
}

/// Check that a scan request may name bundle `id` and return the
/// statement's row ID: a current bundle, compared by a Check or a Verify
/// with one directory target of unlimited depth, its base.
pub(crate) fn validate_request(conn: &Connection, id: &str, op: Operation, targets: &[Target]) -> Result<i64> {
    if op == Operation::Inventory {
        return Err(Error::Invalid(
            "an inventory reads no content, so it cannot check a bundle; request a check or a verify".into(),
        ));
    }
    match targets {
        [t] if t.kind == TargetKind::Dir && t.depth.is_none() => {}
        _ => {
            return Err(Error::Invalid(
                "a bundle check has one target: the base directory to check, with unlimited depth".into(),
            ));
        }
    }
    let (row, statement) = crate::links::statement(conn, id)?;
    if !statement.bundle {
        return Err(Error::Invalid(format!("{id} is not a bundle")));
    }
    if statement.status != "current" {
        return Err(Error::Conflict(format!(
            "{id} is {}; check the current bundle instead",
            statement.status
        )));
    }
    Ok(row)
}

/// The mapping of a bundle: each link's relative path and Blob.
pub(crate) fn expected(conn: &Connection, statement: i64) -> Result<Vec<Expected>> {
    let mut stmt = conn.prepare_cached(
        "SELECT relative_path, blob_id FROM manifest_links WHERE statement_id = ?1 AND relative_path IS NOT NULL
         ORDER BY ordinal",
    )?;
    let rows = stmt.query_map([statement], |r| Ok(Expected { path: r.get(0)?, blob: r.get(1)? }))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// For a published scan that named a bundle, record its check. Runs in the
/// publication transaction, and in a rebuild.
pub(crate) fn record_check(conn: &Connection, scan_id: i64, seq: i64) -> Result<()> {
    let (statement, targets): (Option<i64>, String) = conn.query_row(
        "SELECT bundle_statement_id, targets FROM scans WHERE id = ?1",
        [scan_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let Some(statement) = statement else {
        return Ok(());
    };
    let targets: Vec<Target> = serde_json::from_str(&targets)?;
    let base = match targets.as_slice() {
        [t] => pathenc::decode_relative(&t.path)?,
        _ => return Err(Error::Invalid(format!("scan #{scan_id} names a bundle but not one base"))),
    };
    let report = report::expected_tree(conn, scan_id, &base, &expected(conn, statement)?)?;
    let state = BundleState::of(&report.counts);
    conn.execute(
        "INSERT INTO bundle_checks (scan_id, statement_id, base, publication_seq, state, report)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![scan_id, statement, base, seq, state.as_str(), serde_json::to_string(&report)?],
    )?;
    Ok(())
}

// ----- views ---------------------------------------------------------------

/// One check of a bundle at a base.
#[derive(Serialize, Clone, Debug)]
pub struct CheckSummary {
    /// The scan that checked it; its numeric ID.
    pub scan: i64,
    pub operation: String,
    pub base: String,
    pub publication_seq: i64,
    /// When the scan finished.
    pub checked_at: Option<i64>,
    /// `intact`, `plausibly_intact`, `damaged`, or `unresolved`.
    pub state: String,
    pub counts: Value,
    /// Computed when read, not stored: a publication after this check's
    /// changed what the catalog holds about one of the bundle's paths under
    /// the base, so the check may be out of date (`newer_evidence`).
    pub newer_evidence: bool,
    /// A user dismissed this check: views do not show the bundle at the
    /// base while it is the latest there (`dismiss_check`).
    pub dismissed: bool,
}

/// A check with its report.
#[derive(Serialize, Clone, Debug)]
pub struct CheckDetail {
    /// The bundle's statement.
    pub statement: String,
    #[serde(flatten)]
    pub summary: CheckSummary,
    /// `{counts, paths, added, structure, unlisted}` (`report::TreeReport`).
    pub report: Value,
}

/// A check without its report: the counts are read from it in SQL, so a
/// large report is not parsed for a summary.
const CHECK_SELECT: &str = "SELECT c.scan_id, s.operation, c.base, c.publication_seq, s.finished_at, c.state,
        json_extract(c.report, '$.counts'), l.public_id, c.statement_id
    FROM bundle_checks c JOIN scans s ON s.id = c.scan_id JOIN link_statements l ON l.id = c.statement_id";

/// A check as stored, with what `newer_evidence` needs.
struct Stored {
    detail: CheckDetail,
    statement: i64,
    base: Vec<u8>,
}

fn check_row(r: &rusqlite::Row) -> rusqlite::Result<Stored> {
    let counts: Value = serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or(Value::Null);
    let base: Vec<u8> = r.get(2)?;
    Ok(Stored {
        detail: CheckDetail {
            statement: r.get(7)?,
            summary: CheckSummary {
                scan: r.get(0)?,
                operation: r.get(1)?,
                base: pathenc::encode(&base),
                publication_seq: r.get(3)?,
                checked_at: r.get(4)?,
                state: r.get(5)?,
                counts,
                newer_evidence: false,
                dismissed: false,
            },
            report: Value::Null,
        },
        statement: r.get(8)?,
        base,
    })
}

/// The occurrences at the paths of bundle `?1` under base `?2`, any epoch:
/// each link's location is found through the unique index on paths, the
/// base and the relative path joined in SQL (`||` copies the bytes, and the
/// cast keeps them a BLOB, so names that are not UTF-8 match too).
const AT_PATHS: &str = "manifest_links k
    JOIN locations l ON l.path = CAST(CASE WHEN length(?2) = 0 THEN k.relative_path
                                          ELSE ?2 || X'2F' || k.relative_path END AS BLOB)
    JOIN occurrences o ON o.location_id = l.id
    WHERE k.statement_id = ?1 AND k.relative_path IS NOT NULL";

/// Whether a publication after `seq` changed what the catalog holds about
/// one of the bundle's paths under `base`, in any epoch: an occurrence there
/// began or ended, or its kind, size, timestamps, content state or Blob, the
/// Blobs ruled out there, or its issue changed (`occurrences.changed_seq`).
/// A scan that observes the same files and reaches the same conclusions is
/// not newer evidence. The bundle check at `seq` may then be out of date;
/// nothing says how. One query.
pub(crate) fn newer_evidence(conn: &Connection, statement: i64, base: &[u8], seq: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT EXISTS (SELECT 1 FROM {AT_PATHS} AND (o.changed_seq > ?3 OR o.ended_seq > ?3))"
        ))?
        .query_row(params![statement, base, seq], |r| r.get(0))?)
}

/// What changed after a check at one of its bundle's paths.
pub(crate) struct Seen {
    /// Root-relative.
    pub path: Vec<u8>,
    /// The newest such occurrence: when it began, when what it holds last
    /// changed, and its end.
    pub first_seq: i64,
    pub changed_seq: i64,
    pub ended_seq: Option<i64>,
    pub end_reason: Option<String>,
}

/// What changed after `seq` at the bundle's paths under `base`, by path.
pub(crate) fn newer_at(conn: &Connection, statement: i64, base: &[u8], seq: i64) -> Result<Vec<Seen>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT l.path, o.first_seq, o.changed_seq, o.ended_seq, o.end_reason FROM {AT_PATHS}
           AND (o.changed_seq > ?3 OR o.ended_seq > ?3)
           AND o.id = (SELECT max(o2.id) FROM occurrences o2 WHERE o2.location_id = l.id
                       AND (o2.changed_seq > ?3 OR o2.ended_seq > ?3))
         ORDER BY l.path"
    ))?;
    let rows = stmt.query_map(params![statement, base, seq], |r| {
        Ok(Seen {
            path: r.get(0)?,
            first_seq: r.get(1)?,
            changed_seq: r.get(2)?,
            ended_seq: r.get(3)?,
            end_reason: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Whether anything of the bundle is at `base` now: a current occurrence,
/// in epoch `epoch`, at one of its paths.
pub(crate) fn occurs_at(conn: &Connection, statement: i64, base: &[u8], epoch: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT EXISTS (SELECT 1 FROM {AT_PATHS} AND o.epoch_id = ?3 AND o.ended_seq IS NULL)"
        ))?
        .query_row(params![statement, base, epoch], |r| r.get(0))?)
}

/// Whether the catalog shows `base` listable now: a current directory
/// occurrence in epoch `epoch` whose latest listing did not fail. While it
/// does not (gone, not a directory, inaccessible), every path of a bundle
/// check there stays unresolved, and a Verify of it would change nothing.
pub(crate) fn base_listable(conn: &Connection, base: &[u8], epoch: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM occurrences o JOIN locations l ON l.id = o.location_id
                            WHERE l.path = ?1 AND o.epoch_id = ?2 AND o.ended_seq IS NULL
                              AND o.kind = 'dir' AND o.listing_issue IS NULL)",
        )?
        .query_row(params![base, epoch], |r| r.get(0))?)
}

/// The paths a stored check left unresolved, relative to its base, with
/// the reason for each, by path.
pub(crate) fn unresolved_paths(conn: &Connection, scan_id: i64) -> Result<Vec<(String, Option<String>)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT json_extract(p.value, '$.path'), json_extract(p.value, '$.reason')
         FROM bundle_checks c, json_each(c.report, '$.paths') p
         WHERE c.scan_id = ?1 AND json_extract(p.value, '$.outcome') = 'unresolved'
         ORDER BY 1",
    )?;
    let rows = stmt.query_map([scan_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn complete(conn: &Connection, s: Stored) -> Result<CheckDetail> {
    let mut d = s.detail;
    d.summary.newer_evidence = newer_evidence(conn, s.statement, &s.base, d.summary.publication_seq)?;
    d.summary.dismissed = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM bundle_dismissals WHERE statement_id = ?1 AND base = ?2 AND scan_id = ?3)",
        )?
        .query_row(params![s.statement, s.base, d.summary.scan], |r| r.get(0))?;
    Ok(d)
}

// ----- dismissals ----------------------------------------------------------

/// The base in words, for a summary.
fn shown(base: &[u8]) -> String {
    if base.is_empty() { "the root".into() } else { pathenc::encode(base) }
}

/// Dismiss bundle `id`'s check at `base` (the text form), which must be
/// its latest there, be scan `scan`'s, and be damaged or unresolved: while
/// it is the latest check there, views do not show the bundle at the base
/// (it is not damaged there, nor marked, nor proposed). A semantic operation,
/// `dismiss_bundle_check`; the check itself is untouched, and a later check
/// at the base is not covered. Returns the operation, or `None` when that
/// check was dismissed already.
pub fn dismiss_check(conn: &Connection, id: &str, base: &str, scan: i64) -> Result<Option<String>> {
    let tx = crate::catalog::atomic(conn)?;
    let (row, statement) = crate::links::statement(&tx, id)?;
    if !statement.bundle {
        return Err(Error::Invalid(format!("{id} is not a bundle")));
    }
    if statement.status != "current" {
        return Err(Error::Conflict(format!("{id} is {}; only a current bundle's check is dismissed", statement.status)));
    }
    let base = pathenc::decode_relative(base)?;
    let latest = latest_check_at(&tx, row, &base)?
        .ok_or_else(|| Error::NotFound(format!("check of {id} at {:?}", pathenc::encode(&base))))?;
    if latest.scan != scan {
        return Err(Error::Conflict(format!(
            "the latest check of {id} at {} is scan #{}, not #{scan}; review it before dismissing it",
            shown(&base),
            latest.scan
        )));
    }
    let before: Option<i64> = tx
        .query_row(
            "SELECT scan_id FROM bundle_dismissals WHERE statement_id = ?1 AND base = ?2",
            params![row, base],
            |r| r.get(0),
        )
        .optional()?;
    if before == Some(scan) {
        return Ok(None);
    }
    // Dismissing a healthy check would hide later damage at the base.
    if !matches!(latest.state.as_str(), "damaged" | "unresolved") {
        return Err(Error::Conflict(format!(
            "the check of {id} at {} is {}: only a damaged or unresolved check is dismissed, for a check at the wrong directory or one the bundle left; dismissing this one would hide later damage there",
            shown(&base),
            latest.state.replace('_', " ")
        )));
    }
    let (op_row, op) = crate::semantic::record_op_row(
        &tx,
        "dismiss_bundle_check",
        &format!("Dismissed the check of bundle {id} at {} (scan #{scan})", shown(&base)),
        json!([{
            "entity": {"bundle": id, "base": pathenc::encode(&base)},
            "before": before.map(|s| json!({"scan": s})),
            "after": {"scan": scan},
        }]),
        None,
    )?;
    tx.execute(
        "INSERT INTO bundle_dismissals (statement_id, base, scan_id, semantic_op_id, dismissed_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (statement_id, base) DO UPDATE SET scan_id = excluded.scan_id,
             semantic_op_id = excluded.semantic_op_id, dismissed_at = excluded.dismissed_at",
        params![row, base, scan, op_row, crate::ids::now_ms()],
    )?;
    tx.commit()?;
    Ok(Some(op))
}

/// Undo the dismissal of bundle `id`'s check at `base`: views show the
/// bundle there again. A semantic operation,
/// `undo_bundle_check_dismissal`. Returns the operation, or `None` when
/// there was no dismissal to undo.
pub fn undo_dismissal(conn: &Connection, id: &str, base: &str) -> Result<Option<String>> {
    let tx = crate::catalog::atomic(conn)?;
    let (row, statement) = crate::links::statement(&tx, id)?;
    if !statement.bundle {
        return Err(Error::Invalid(format!("{id} is not a bundle")));
    }
    let base = pathenc::decode_relative(base)?;
    let before: Option<i64> = tx
        .query_row(
            "SELECT scan_id FROM bundle_dismissals WHERE statement_id = ?1 AND base = ?2",
            params![row, base],
            |r| r.get(0),
        )
        .optional()?;
    let Some(scan) = before else {
        return Ok(None);
    };
    let (_, op) = crate::semantic::record_op_row(
        &tx,
        "undo_bundle_check_dismissal",
        &format!("Undid the dismissal of the check of bundle {id} at {} (scan #{scan})", shown(&base)),
        json!([{
            "entity": {"bundle": id, "base": pathenc::encode(&base)},
            "before": {"scan": scan},
            "after": null,
        }]),
        None,
    )?;
    tx.execute("DELETE FROM bundle_dismissals WHERE statement_id = ?1 AND base = ?2", params![row, base])?;
    tx.commit()?;
    Ok(Some(op))
}

/// The latest check of a bundle (a statement row ID) at each base where it
/// was checked, by base.
pub fn latest_checks(conn: &Connection, statement: i64) -> Result<Vec<CheckSummary>> {
    let stored: Vec<Stored> = conn
        .prepare_cached(&format!(
            "{CHECK_SELECT} WHERE c.statement_id = ?1
               AND c.publication_seq = (SELECT max(d.publication_seq) FROM bundle_checks d
                                        WHERE d.statement_id = c.statement_id AND d.base = c.base)
             ORDER BY c.base"
        ))?
        .query_map([statement], check_row)?
        .collect::<rusqlite::Result<_>>()?;
    stored.into_iter().map(|s| Ok(complete(conn, s)?.summary)).collect()
}

/// The latest check of a bundle at one base, if any.
pub fn latest_check_at(conn: &Connection, statement: i64, base: &[u8]) -> Result<Option<CheckSummary>> {
    let stored = conn
        .prepare_cached(&format!(
            "{CHECK_SELECT} WHERE c.statement_id = ?1 AND c.base = ?2 ORDER BY c.publication_seq DESC LIMIT 1"
        ))?
        .query_row(params![statement, base], check_row)
        .optional()?;
    stored.map(|s| Ok(complete(conn, s)?.summary)).transpose()
}

/// The bundle check of scan `scan_id`, with its report.
pub fn check_detail(conn: &Connection, scan_id: i64) -> Result<CheckDetail> {
    let stored = conn
        .query_row(&format!("{CHECK_SELECT} WHERE c.scan_id = ?1"), [scan_id], check_row)
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("bundle check of scan #{scan_id}")))?;
    let mut d = complete(conn, stored)?;
    let report: String = conn.query_row("SELECT report FROM bundle_checks WHERE scan_id = ?1", [scan_id], |r| r.get(0))?;
    d.report = serde_json::from_str(&report)?;
    Ok(d)
}

/// The bundle check of scan `scan_id`, without its report; none for a scan
/// that named no bundle or was not published.
pub fn check_of_scan(conn: &Connection, scan_id: i64) -> Result<Option<CheckSummary>> {
    let stored = conn
        .prepare_cached(&format!("{CHECK_SELECT} WHERE c.scan_id = ?1"))?
        .query_row([scan_id], check_row)
        .optional()?;
    stored.map(|s| Ok(complete(conn, s)?.summary)).transpose()
}
