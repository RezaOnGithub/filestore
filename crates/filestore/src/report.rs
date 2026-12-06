//! The expected-tree report (DESIGN.md §3.3): what one scan found under a
//! base directory, compared with a mapping from relative path to expected
//! Blob. Bundle checks use it (§12.3, `bundles.rs`); the restore comparison
//! report is to reuse it (PLANS.md section 4).
//!
//! The report reads only the evidence of the scan that checked the tree:
//! its listings and reads under the base, the final attempt of each. It
//! never reads the projection, so it is a function of that scan's evidence
//! and the mapping, which never change.
//!
//! Every expected path is classified exactly once:
//!
//! * **verified match**: a full read recognized the expected Blob, at a
//!   confirmed location;
//! * **sample match**: a sample comparison with the expected Blob agreed,
//!   at a confirmed location;
//! * **changed**: at a confirmed location, a full read recognized other
//!   content, a size or sample comparison with the expected Blob differed,
//!   the scan recorded that earlier evidence at that very occurrence had
//!   already ruled the expected Blob out (`compare_source = 'contradicted'`;
//!   it is not sampled again), or what is there is not a regular file (a
//!   usable listing shows a directory, a symlink, or another type);
//! * **missing**: a usable listing (complete, stable, and confirmed at its
//!   path) of the containing directory, or of a directory above it, shows
//!   that nothing, or no directory, is where the path leads;
//! * **unresolved**: anything else, among them a failed or unstable read, a
//!   comparison without a baseline, an unconfirmed location, and a path
//!   below a directory that the scan did not list usably. Absence comes
//!   only from a usable listing (AGENTS.md invariant 4).
//!
//! Regular files under the base that the mapping does not list are
//! *added*. Other entries the mapping does not account for (directories it
//! does not imply, symlinks, other types, and a non-directory where it
//! implies a directory) are structural differences, and directories whose
//! contents the scan did not establish are listed as unlisted. The
//! exception budget and thresholds of the restore report (§3.3) are left
//! to that report.

use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;

use crate::{Result, pathenc};

/// An expected file: its path relative to the base and its Blob (row ID).
#[derive(Clone, Debug)]
pub struct Expected {
    pub path: Vec<u8>,
    pub blob: i64,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    VerifiedMatch,
    SampleMatch,
    Changed,
    Missing,
    Unresolved,
}

/// The classification of one expected path.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct PathResult {
    /// Relative to the base, in the text form of `pathenc`.
    pub path: String,
    /// The expected Blob's public ID.
    pub expected: String,
    pub outcome: Outcome,
    /// Changed: the Blob that a full read recognized there instead.
    pub found: Option<String>,
    /// Changed: what is there instead of a regular file (`dir`, `symlink`,
    /// `other`).
    pub kind: Option<String>,
    /// Why, in words, for every outcome but a match.
    pub reason: Option<String>,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct ReportCounts {
    pub expected: u64,
    pub verified_match: u64,
    pub sample_match: u64,
    pub changed: u64,
    pub missing: u64,
    pub unresolved: u64,
    pub added: u64,
}

/// An entry under the base that the mapping does not account for.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Structural {
    /// Relative to the base.
    pub path: String,
    /// What the listing shows there: `file`, `dir`, `symlink`, `other`, or
    /// null when its metadata could not be read.
    pub kind: Option<String>,
    /// `dir` where the mapping implies a directory; null where it expects
    /// nothing.
    pub expected: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct TreeReport {
    pub counts: ReportCounts,
    /// One per expected path, ordered by path.
    pub paths: Vec<PathResult>,
    /// Regular files under the base that the mapping does not list,
    /// relative to it.
    pub added: Vec<String>,
    pub structure: Vec<Structural>,
    /// Directories under the base, the base itself as `""`, whose contents
    /// the scan did not establish: not listed, or not usably (a failure, an
    /// unstable or unconfirmed listing, a directory on another filesystem).
    /// Files below them may be missing from `added`.
    pub unlisted: Vec<String>,
}

struct Entry {
    kind: Option<String>,
    boundary: bool,
}

struct Listing {
    /// Complete, stable, and confirmed at its path: it can establish absence.
    usable: bool,
    /// Its entries are about the directory at this path.
    confirmed: bool,
    detail: String,
    entries: HashMap<Vec<u8>, Entry>,
}

struct ReadRow {
    content: String,
    reason: Option<String>,
    recognized: Option<i64>,
    compared: Option<i64>,
    /// `contradicted`: the compared Blob had already been ruled out at this
    /// occurrence, so it was compared by size only.
    source: Option<String>,
    location: String,
    location_reason: Option<String>,
    opened_kind: Option<String>,
}

fn under(base: &[u8], path: &[u8]) -> Option<Vec<u8>> {
    if base.is_empty() {
        return Some(path.to_vec());
    }
    if path == base {
        return Some(Vec::new());
    }
    (path.starts_with(base) && path.get(base.len()) == Some(&b'/')).then(|| path[base.len() + 1..].to_vec())
}

/// A relative path for messages.
fn name(rel: &[u8]) -> String {
    if rel.is_empty() { "the base directory".into() } else { pathenc::encode(rel) }
}

/// Classify the tree under `base` (root-relative) as scan `scan_id` found
/// it, against `expected`.
pub fn expected_tree(conn: &Connection, scan_id: i64, base: &[u8], expected: &[Expected]) -> Result<TreeReport> {
    // The final listing attempt of each directory under the base, by path
    // relative to the base.
    let mut listings: HashMap<Vec<u8>, (i64, Listing)> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT e.id, l.path, x.listing, x.stability, x.location_check, x.reason, x.location_reason
             FROM enumerations e JOIN enumeration_results x ON x.enumeration_id = e.id
             JOIN locations l ON l.id = e.location_id
             WHERE e.scan_id = ?1 ORDER BY e.start_order",
        )?;
        let rows = stmt.query_map([scan_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Vec<u8>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })?;
        for row in rows {
            let (id, path, listing, stability, location, reason, location_reason) = row?;
            let Some(rel) = under(base, &path) else { continue };
            let confirmed = location == "confirmed" && listing != "failed";
            let detail = if listing == "failed" {
                format!("its listing failed: {}", reason.unwrap_or_default())
            } else if location != "confirmed" {
                format!("its listing could not be confirmed at its path ({location}: {})", location_reason.unwrap_or_default())
            } else {
                format!("its listing was {listing} and {stability}{}", reason.map(|r| format!(": {r}")).unwrap_or_default())
            };
            let usable = confirmed && listing == "complete" && stability == "stable";
            listings.insert(rel, (id, Listing { usable, confirmed, detail, entries: HashMap::new() }));
        }
    }
    {
        let by_enum: HashMap<i64, Vec<u8>> = listings.iter().map(|(rel, (id, _))| (*id, rel.clone())).collect();
        let mut stmt = conn.prepare(
            "SELECT o.enumeration_id, l.name, o.kind, o.boundary FROM observations o
             JOIN locations l ON l.id = o.location_id
             WHERE o.scan_id = ?1 AND o.role = 'entry'",
        )?;
        let rows = stmt.query_map([scan_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, bool>(3)?))
        })?;
        for row in rows {
            let (enumeration, name, kind, boundary) = row?;
            if let Some(dir) = by_enum.get(&enumeration) {
                listings.get_mut(dir).unwrap().1.entries.insert(name, Entry { kind, boundary });
            }
        }
    }
    let listings: HashMap<Vec<u8>, Listing> = listings.into_iter().map(|(k, (_, l))| (k, l)).collect();

    // The final read attempt at each path under the base.
    let mut reads: HashMap<Vec<u8>, ReadRow> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT l.path, x.content, x.reason, x.recognized_blob_id, r.compared_blob_id, x.location_check,
                    x.location_reason, o.kind, r.compare_source
             FROM reads r JOIN read_results x ON x.read_id = r.id JOIN locations l ON l.id = r.location_id
             LEFT JOIN observations o ON o.id = r.opened_obs_id
             WHERE r.scan_id = ?1 ORDER BY r.start_order",
        )?;
        let rows = stmt.query_map([scan_id], |r| {
            Ok((
                r.get::<_, Vec<u8>>(0)?,
                ReadRow {
                    content: r.get(1)?,
                    reason: r.get(2)?,
                    recognized: r.get(3)?,
                    compared: r.get(4)?,
                    location: r.get(5)?,
                    location_reason: r.get(6)?,
                    opened_kind: r.get(7)?,
                    source: r.get(8)?,
                },
            ))
        })?;
        for row in rows {
            let (path, rd) = row?;
            if let Some(rel) = under(base, &path) {
                reads.insert(rel, rd);
            }
        }
    }

    let mut blob_ids: Vec<i64> = expected.iter().map(|x| x.blob).collect();
    blob_ids.extend(reads.values().filter_map(|r| r.recognized));
    let public = public_ids(conn, &blob_ids)?;
    let public_of = |id: i64| public.get(&id).cloned().unwrap_or_default();

    let mut sorted: Vec<&Expected> = expected.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let expected_files: HashSet<&[u8]> = sorted.iter().map(|x| x.path.as_slice()).collect();
    let mut implied_dirs: HashSet<Vec<u8>> = HashSet::new();
    for x in &sorted {
        let mut p = x.path.as_slice();
        while let Some(parent) = pathenc::parent(p).filter(|p| !p.is_empty()) {
            implied_dirs.insert(parent.to_vec());
            p = parent;
        }
    }

    let mut counts = ReportCounts::default();
    let mut paths = Vec::with_capacity(sorted.len());
    for x in sorted {
        let mut res = PathResult {
            path: pathenc::encode(&x.path),
            expected: public_of(x.blob),
            outcome: Outcome::Unresolved,
            found: None,
            kind: None,
            reason: None,
        };
        match reads.get(&x.path) {
            Some(rd) => classify_read(&mut res, rd, x.blob, &public_of),
            None => classify_namespace(&mut res, &listings, &x.path),
        }
        counts.expected += 1;
        match res.outcome {
            Outcome::VerifiedMatch => counts.verified_match += 1,
            Outcome::SampleMatch => counts.sample_match += 1,
            Outcome::Changed => counts.changed += 1,
            Outcome::Missing => counts.missing += 1,
            Outcome::Unresolved => counts.unresolved += 1,
        }
        paths.push(res);
    }

    let mut added = BTreeSet::new();
    let mut structure = Vec::new();
    let mut unlisted = BTreeSet::new();
    if !listings.get(b"".as_slice()).is_some_and(|l| l.usable) {
        unlisted.insert(Vec::new());
    }
    for (dir, l) in &listings {
        if !l.confirmed {
            continue;
        }
        for (entry_name, e) in &l.entries {
            let rel = pathenc::join(dir, entry_name);
            if expected_files.contains(rel.as_slice()) {
                continue;
            }
            let is_dir = e.kind.as_deref() == Some("dir");
            if is_dir && (e.boundary || !listings.get(&rel).is_some_and(|l| l.usable)) {
                unlisted.insert(rel.clone());
            }
            if e.kind.as_deref() == Some("file") {
                added.insert(rel.clone());
            }
            let wants_dir = implied_dirs.contains(&rel);
            if (wants_dir && !is_dir) || (!wants_dir && e.kind.as_deref() != Some("file")) {
                structure.push(Structural {
                    path: pathenc::encode(&rel),
                    kind: e.kind.clone(),
                    expected: wants_dir.then(|| "dir".to_string()),
                });
            }
        }
    }
    structure.sort_by(|a, b| a.path.cmp(&b.path));
    counts.added = added.len() as u64;
    Ok(TreeReport {
        counts,
        paths,
        added: added.iter().map(|p| pathenc::encode(p)).collect(),
        structure,
        unlisted: unlisted.iter().map(|p| pathenc::encode(p)).collect(),
    })
}

fn classify_read(res: &mut PathResult, rd: &ReadRow, expected: i64, public_of: &dyn Fn(i64) -> String) {
    let confirmed = rd.location == "confirmed";
    let compared_with_expected = rd.compared == Some(expected);
    let (outcome, reason) = match rd.content.as_str() {
        _ if !confirmed && rd.content != "unreadable" && rd.content != "unstable" => (
            Outcome::Unresolved,
            format!(
                "what was read could not be confirmed at this path ({}: {})",
                rd.location,
                rd.location_reason.as_deref().unwrap_or("unknown reason")
            ),
        ),
        "full_recognition" if rd.recognized == Some(expected) => (Outcome::VerifiedMatch, String::new()),
        "full_recognition" => {
            res.found = rd.recognized.map(public_of);
            (Outcome::Changed, "a full read recognized other content".into())
        }
        "sample_match" if compared_with_expected => (Outcome::SampleMatch, String::new()),
        "sample_mismatch" if compared_with_expected => (Outcome::Changed, "the sampled content differs".into()),
        "size_mismatch" if compared_with_expected => (Outcome::Changed, "the size differs".into()),
        // Earlier evidence at this very occurrence had ruled the expected
        // Blob out; the scan recorded that and did not sample it (§7.3).
        "no_baseline" if compared_with_expected && rd.source.as_deref() == Some("contradicted") => (
            Outcome::Changed,
            format!("not compared again: {}", rd.reason.as_deref().unwrap_or("it was ruled out here earlier")),
        ),
        "sample_match" | "sample_mismatch" | "size_mismatch" => {
            (Outcome::Unresolved, "it was compared with another Blob".into())
        }
        "not_regular" => {
            res.kind = rd.opened_kind.clone();
            (Outcome::Changed, "it is not a regular file".into())
        }
        other => (
            Outcome::Unresolved,
            match &rd.reason {
                Some(r) => format!("{}: {r}", other.replace('_', " ")),
                None => other.replace('_', " "),
            },
        ),
    };
    res.outcome = outcome;
    res.reason = (!reason.is_empty()).then_some(reason);
}

/// An expected path the scan did not read: what the listings on the way to
/// it establish.
fn classify_namespace(res: &mut PathResult, listings: &HashMap<Vec<u8>, Listing>, rel: &[u8]) {
    let comps = pathenc::components(rel);
    let mut dir: Vec<u8> = Vec::new();
    let (outcome, reason) = 'walk: {
        for (i, c) in comps.iter().enumerate() {
            let last = i + 1 == comps.len();
            let Some(l) = listings.get(&dir) else {
                break 'walk (Outcome::Unresolved, format!("{} was not listed", name(&dir)));
            };
            if !l.confirmed {
                break 'walk (Outcome::Unresolved, format!("{}: {}", name(&dir), l.detail));
            }
            let child = pathenc::join(&dir, c);
            let Some(e) = l.entries.get(*c) else {
                break 'walk if l.usable {
                    (Outcome::Missing, format!("{} is absent from a complete listing", name(&child)))
                } else {
                    (Outcome::Unresolved, format!("{} is absent, but {}: {}", name(&child), name(&dir), l.detail))
                };
            };
            if e.boundary {
                break 'walk (Outcome::Unresolved, format!("{} is on another filesystem and was not entered", name(&child)));
            }
            let Some(kind) = e.kind.as_deref() else {
                break 'walk (Outcome::Unresolved, format!("the metadata of {} could not be read", name(&child)));
            };
            match (last, kind) {
                (false, "dir") => dir = child,
                (true, "file") => break 'walk (Outcome::Unresolved, "it was listed but not read".into()),
                _ if !l.usable => {
                    break 'walk (Outcome::Unresolved, format!("{} is a {kind}, but {}: {}", name(&child), name(&dir), l.detail));
                }
                (false, _) => {
                    break 'walk (Outcome::Missing, format!("{} is a {kind}, not a directory", name(&child)));
                }
                (true, _) => {
                    res.kind = Some(kind.to_string());
                    break 'walk (Outcome::Changed, format!("it is a {kind}, not a regular file"));
                }
            }
        }
        unreachable!("an expected path has at least one component")
    };
    res.outcome = outcome;
    res.reason = Some(reason);
}

fn public_ids(conn: &Connection, ids: &[i64]) -> Result<HashMap<i64, String>> {
    let mut out = HashMap::new();
    let mut stmt = conn.prepare_cached("SELECT public_id FROM blobs WHERE id = ?1")?;
    for id in ids {
        if out.contains_key(id) {
            continue;
        }
        if let Some(p) = stmt.query_row([id], |r| r.get::<_, String>(0)).optional()? {
            out.insert(*id, p);
        }
    }
    Ok(out)
}
