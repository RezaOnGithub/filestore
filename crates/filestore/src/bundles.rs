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
use serde_json::Value;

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

const CHECK_SELECT: &str = "SELECT c.scan_id, s.operation, c.base, c.publication_seq, s.finished_at, c.state, c.report,
        l.public_id
    FROM bundle_checks c JOIN scans s ON s.id = c.scan_id JOIN link_statements l ON l.id = c.statement_id";

fn check_row(r: &rusqlite::Row) -> rusqlite::Result<CheckDetail> {
    let report: Value = serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or(Value::Null);
    Ok(CheckDetail {
        statement: r.get(7)?,
        summary: CheckSummary {
            scan: r.get(0)?,
            operation: r.get(1)?,
            base: pathenc::encode(&r.get::<_, Vec<u8>>(2)?),
            publication_seq: r.get(3)?,
            checked_at: r.get(4)?,
            state: r.get(5)?,
            counts: report["counts"].clone(),
        },
        report,
    })
}

/// The latest check of a bundle (a statement row ID) at each base where it
/// was checked, by base.
pub fn latest_checks(conn: &Connection, statement: i64) -> Result<Vec<CheckSummary>> {
    let mut stmt = conn.prepare_cached(&format!(
        "{CHECK_SELECT} WHERE c.statement_id = ?1
           AND c.publication_seq = (SELECT max(d.publication_seq) FROM bundle_checks d
                                    WHERE d.statement_id = c.statement_id AND d.base = c.base)
         ORDER BY c.base"
    ))?;
    let rows = stmt.query_map([statement], check_row)?;
    Ok(rows.map(|r| r.map(|c| c.summary)).collect::<rusqlite::Result<_>>()?)
}

/// The latest check of a bundle at one base, if any.
pub fn latest_check_at(conn: &Connection, statement: i64, base: &[u8]) -> Result<Option<CheckSummary>> {
    Ok(conn
        .prepare_cached(&format!(
            "{CHECK_SELECT} WHERE c.statement_id = ?1 AND c.base = ?2 ORDER BY c.publication_seq DESC LIMIT 1"
        ))?
        .query_row(params![statement, base], check_row)
        .optional()?
        .map(|c| c.summary))
}

/// The bundle check of scan `scan_id`, with its report.
pub fn check_detail(conn: &Connection, scan_id: i64) -> Result<CheckDetail> {
    conn.query_row(&format!("{CHECK_SELECT} WHERE c.scan_id = ?1"), [scan_id], check_row)
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("bundle check of scan #{scan_id}")))
}

/// The bundle check of scan `scan_id`, without its report; none for a scan
/// that named no bundle or was not published.
pub fn check_of_scan(conn: &Connection, scan_id: i64) -> Result<Option<CheckSummary>> {
    Ok(conn
        .prepare_cached(&format!("{CHECK_SELECT} WHERE c.scan_id = ?1"))?
        .query_row([scan_id], check_row)
        .optional()?
        .map(|c| c.summary))
}
