//! Advisors: heuristics that read the catalog (never file content) and
//! propose user actions with supporting evidence. Suggestions are computed on
//! demand and not stored; accepting one records the reviewed proposal as
//! provenance, atomically with the scan request or semantic operation.
//!
//! A suggestion's ID is a hash of its advisor and action. Acceptance
//! recomputes the suggestions and requires the same ID to still be offered,
//! so a stale proposal cannot be executed.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

use crate::extract::{ExtractorRequest, Sniff, StreamExtractor};
use crate::ids::{fmt_time, now_ms};
use crate::links::{self, Submission};
use crate::query::{active_epoch, file_status};
use crate::scan::{self, Operation, ScanRef, ScanRequest, Target, TargetKind};
use crate::{Catalog, Error, Result, bundles, pathenc, thumbnail};

pub const ADVISOR_VERSION: u32 = 1;

/// Each advisor's priority: lower comes first. Files whose content is in
/// doubt come first, then the bundle advisor, the semantic proposals, and
/// last the thumbnail backfill.
pub mod priority {
    pub const FIRST_SCAN: u32 = 0;
    pub const CHANGED_CONTENT: u32 = 1;
    /// Files whose size changed.
    pub const MODIFIED_SIZE: u32 = 1;
    /// Files whose timestamps changed.
    pub const MODIFIED_TIMES: u32 = 2;
    pub const LISTING_GAPS: u32 = 1;
    /// Directories that may have been renamed.
    pub const MOVED_DIRS: u32 = 1;
    /// Files that may have moved.
    pub const MOVED_FILES: u32 = 2;
    pub const READ_FAILURES: u32 = 3;
    pub const UNIDENTIFIED_FILES: u32 = 3;
    pub const PLAUSIBLE_ONLY: u32 = 4;
    pub const OVERDUE: u32 = 4;
    pub const BUNDLE_CHECKS: u32 = 5;
    pub const LINEAGE_SUCCESSOR: u32 = 5;
    pub const NAME_SEQUENCE: u32 = 6;
    /// Sidecar manifests beside the files they describe: organising, like
    /// name sequences.
    pub const SIDECAR_LINKS: u32 = 6;
    pub const THUMBNAIL_BACKFILL: u32 = 7;

    /// The advisors about files whose content is in doubt: changed,
    /// modified, possibly moved, unreadable, unidentified, known only by
    /// sample, or verified too long ago.
    pub const CONTENT_IN_DOUBT: [u32; 8] = [
        CHANGED_CONTENT,
        MODIFIED_SIZE,
        MODIFIED_TIMES,
        MOVED_FILES,
        READ_FAILURES,
        UNIDENTIFIED_FILES,
        PLAUSIBLE_ONLY,
        OVERDUE,
    ];
}
const EVIDENCE_LIMIT: usize = 200;
const DAY_MS: i64 = 86_400_000;
const MAX_SEQUENCE: usize = 20;

#[derive(Serialize, Clone, Debug)]
pub struct Evidence {
    pub path: String,
    pub detail: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct ProposedRevision {
    pub blob: String,
    pub label: Option<String>,
    pub path: String,
}

/// A link statement a suggestion proposes: one that names `manifest`, with
/// `base` as its base and one `path` line, the file `path` in it, which
/// holds `blob`. `sidecar` is the name, in `base`, of the file that holds
/// the manifest's Blob.
#[derive(Serialize, Clone, Debug)]
pub struct ProposedStatement {
    pub manifest: String,
    pub base: String,
    pub sidecar: String,
    pub path: String,
    pub blob: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    /// Request a scan. `extractors` are those a Verify names besides the
    /// default ones (`ScanRequest::extractors`), with canonical settings,
    /// and `bundle` the bundle (its statement's public ID) a Check or
    /// Verify checks at its one target (`ScanRequest::bundle`), so that
    /// the suggestion's ID changes with them.
    Scan {
        operation: Operation,
        targets: Vec<Target>,
        extractors: Vec<ExtractorRequest>,
        bundle: Option<String>,
    },
    /// Create a Lineage whose revisions form a chain in the given order.
    CreateLineage {
        title: String,
        revisions: Vec<ProposedRevision>,
    },
    /// Add `blob` as a revision whose parent is `parent`.
    AddRevision {
        lineage: String,
        lineage_title: String,
        parent: String,
        parent_label: Option<String>,
        revision: ProposedRevision,
    },
    /// Submit these link statements (DESIGN.md §12.2), each linking one
    /// file to a manifest as a whole, with the advisor as their submitter.
    LinkStatements { statements: Vec<ProposedStatement> },
}

impl Action {
    /// A scan that names no extractors besides the default ones, and no
    /// bundle.
    fn scan(operation: Operation, targets: Vec<Target>) -> Action {
        Action::Scan {
            operation,
            targets,
            extractors: Vec::new(),
            bundle: None,
        }
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Suggestion {
    pub id: String,
    pub advisor: String,
    pub advisor_version: u32,
    pub priority: u32,
    pub title: String,
    pub reason: String,
    pub uncertainty: String,
    pub resolves: String,
    pub action: Action,
    pub evidence: Vec<Evidence>,
    pub evidence_total: usize,
    pub input_seq: i64,
}

struct Cur {
    path: Vec<u8>,
    parent: Option<i64>,
    kind: Option<String>,
    content: String,
    blob: Option<i64>,
    modified_size: bool,
    modified_any: bool,
    issue: Option<String>,
    issue_detail: Option<String>,
    verified_at: Option<i64>,
    listed: bool,
    listing_stale: bool,
    listing_issue: Option<String>,
    boundary: bool,
    ino: Option<i64>,
    first_seq: i64,
    location: i64,
    prev_blob: Option<i64>,
}

struct Ctx<'a> {
    conn: &'a Connection,
    seq: i64,
    horizon_days: i64,
    current: HashMap<i64, Cur>,
    blob_public: HashMap<i64, String>,
}

fn suggestion_id(advisor: &str, action: &Action) -> String {
    let mut h = blake3::Hasher::new();
    h.update(advisor.as_bytes());
    h.update(serde_json::to_string(action).unwrap_or_default().as_bytes());
    format!("sug_{}", &h.finalize().to_hex()[..20])
}

#[allow(clippy::too_many_arguments)]
fn make(
    advisor: &str,
    priority: u32,
    title: String,
    reason: &str,
    uncertainty: &str,
    resolves: &str,
    action: Action,
    mut evidence: Vec<Evidence>,
    seq: i64,
) -> Suggestion {
    let total = evidence.len();
    evidence.truncate(EVIDENCE_LIMIT);
    Suggestion {
        id: suggestion_id(advisor, &action),
        advisor: advisor.into(),
        advisor_version: ADVISOR_VERSION,
        priority,
        title,
        reason: reason.into(),
        uncertainty: uncertainty.into(),
        resolves: resolves.into(),
        action,
        evidence,
        evidence_total: total,
        input_seq: seq,
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

pub fn suggestions(cat: &Catalog) -> Result<Vec<Suggestion>> {
    let conn = &cat.conn;
    let Some(epoch) = active_epoch(conn)? else {
        return Ok(vec![make(
            "first-scan",
            priority::FIRST_SCAN,
            "Inventory the whole root".into(),
            "Nothing has been scanned yet.",
            "Inventory reads names and metadata only; no content is identified.",
            "Establishes the hierarchy so content can be verified selectively.",
            Action::scan(
                Operation::Inventory,
                vec![Target {
                    path: String::new(),
                    kind: TargetKind::Dir,
                    depth: None,
                    compare_blob: None,
                    manifests: Vec::new(),
                }],
            ),
            Vec::new(),
            0,
        )]);
    };
    let mut ctx = Ctx {
        conn,
        seq: cat.publication_seq()?,
        horizon_days: cat.verify_horizon_days(),
        current: HashMap::new(),
        blob_public: HashMap::new(),
    };
    let mut stmt = conn.prepare(
        "SELECT o.id, l.path, o.parent_occ_id, o.kind, o.content, o.content_blob_id, o.size, o.mtime_ns,
                o.ctime_ns, o.ev_size, o.ev_mtime_ns, o.ev_ctime_ns, o.issue, o.issue_detail, o.verified_at,
                o.listing_enum_id IS NOT NULL, o.listing_stale, o.listing_issue, o.boundary, o.ino, o.first_seq,
                o.location_id, o.prev_blob_id
         FROM occurrences o JOIN locations l ON l.id = o.location_id
         WHERE o.epoch_id = ?1 AND o.ended_seq IS NULL",
    )?;
    let mut rows = stmt.query([epoch])?;
    while let Some(r) = rows.next()? {
        let size: Option<i64> = r.get(6)?;
        let ev_size: Option<i64> = r.get(9)?;
        let content: String = r.get(4)?;
        let has_ev = content == "verified" || content == "plausible";
        let modified_size = has_ev && size != ev_size;
        let modified_any = has_ev
            && (modified_size
                || r.get::<_, Option<i64>>(7)? != r.get::<_, Option<i64>>(10)?
                || r.get::<_, Option<i64>>(8)? != r.get::<_, Option<i64>>(11)?);
        ctx.current.insert(
            r.get(0)?,
            Cur {
                path: r.get(1)?,
                parent: r.get(2)?,
                kind: r.get(3)?,
                content,
                blob: r.get(5)?,
                modified_size,
                modified_any,
                issue: r.get(12)?,
                issue_detail: r.get(13)?,
                verified_at: r.get(14)?,
                listed: r.get(15)?,
                listing_stale: r.get(16)?,
                listing_issue: r.get(17)?,
                boundary: r.get(18)?,
                ino: r.get(19)?,
                first_seq: r.get(20)?,
                location: r.get(21)?,
                prev_blob: r.get(22)?,
            },
        );
    }
    drop(rows);
    drop(stmt);
    let mut stmt = conn.prepare("SELECT id, public_id FROM blobs")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
        let (id, p) = row?;
        ctx.blob_public.insert(id, p);
    }

    let mut out = Vec::new();
    let (moves, moved_files, moved_dirs) = possible_moves(&ctx, epoch)?;
    out.extend(moves);
    out.extend(read_failures(&ctx));
    out.extend(changed_content(&ctx));
    out.extend(modified_files(&ctx));
    out.extend(listing_gaps(&ctx, epoch, &moved_dirs)?);
    out.extend(unidentified(&ctx, &moved_files));
    out.extend(plausible_only(&ctx));
    out.extend(overdue(&ctx));
    out.extend(thumbnail_backfill(&ctx)?);
    out.extend(bundle_checks(&ctx, epoch)?);
    out.extend(lineage_successors(&ctx)?);
    out.extend(name_sequences(&ctx)?);
    out.extend(sidecar_links(&ctx, epoch)?);
    out.sort_by_key(|s| s.priority);
    Ok(out)
}

pub fn find(cat: &Catalog, id: &str) -> Result<Suggestion> {
    suggestions(cat)?.into_iter().find(|s| s.id == id).ok_or_else(|| {
        Error::Conflict(
            "this suggestion is no longer offered: the catalog changed since it was computed; review the current suggestions".into(),
        )
    })
}

pub fn record_provenance(conn: &Connection, s: &Suggestion, modifications: Option<Value>) -> Result<i64> {
    let mut proposal = serde_json::to_value(s)?;
    if let Some(m) = modifications {
        proposal["user_modifications"] = m;
    }
    conn.execute(
        "INSERT INTO action_provenance (advisor, advisor_version, suggestion_id, input_seq, proposal, accepted_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![s.advisor, s.advisor_version, s.id, s.input_seq, proposal.to_string(), now_ms()],
    )?;
    Ok(conn.last_insert_rowid())
}

/// What accepting a suggestion did: the scan it queued, or the link
/// statements it submitted.
#[derive(Serialize, Clone, Debug)]
#[serde(untagged)]
pub enum Accepted {
    Scan(ScanRef),
    Statements { statements: Vec<links::Accepted> },
}

/// Accept a suggestion that proposes a scan or link statements: what it
/// proposes and its provenance are recorded in one transaction. A
/// semantic change is accepted through its own operation instead.
pub fn accept(cat: &Catalog, id: &str) -> Result<Accepted> {
    let s = find(cat, id)?;
    match &s.action {
        Action::Scan { .. } => Ok(Accepted::Scan(queue(cat, &s)?)),
        Action::LinkStatements { .. } => Ok(Accepted::Statements { statements: link(&cat.conn, &s)? }),
        _ => Err(Error::Invalid("this suggestion is a semantic change; review and accept it from its dialog".into())),
    }
}

/// Accept a scan suggestion: the queued request, with its extractors and
/// bundle, and its provenance are recorded in one transaction.
pub fn accept_scan(cat: &Catalog, id: &str) -> Result<ScanRef> {
    queue(cat, &find(cat, id)?)
}

/// Accept a link suggestion (`accept`).
pub fn accept_links(cat: &Catalog, id: &str) -> Result<Vec<links::Accepted>> {
    link(&cat.conn, &find(cat, id)?)
}

/// Queue the scan that suggestion `s` proposes, with its provenance.
fn queue(cat: &Catalog, s: &Suggestion) -> Result<ScanRef> {
    let Action::Scan {
        operation,
        targets,
        extractors,
        bundle,
    } = &s.action
    else {
        return Err(Error::Invalid("this suggestion is a semantic change; review and accept it from its dialog".into()));
    };
    let tx = crate::catalog::atomic(&cat.conn)?;
    let prov = record_provenance(&tx, s, None)?;
    let r = scan::submit(
        &tx,
        &ScanRequest {
            operation: *operation,
            targets: targets.clone(),
            extractors: extractors.clone(),
            bundle: bundle.clone(),
        },
        Some(prov),
    )?;
    tx.commit()?;
    Ok(r)
}

/// How the sidecar advisor names itself as the submitter of the statements
/// its accepted suggestions submit (DESIGN.md §12.2).
pub const SIDECAR_ADVISOR: &str = "sidecar-links";
const SIDECAR_CONFIGURATION: &str =
    "a manifest of one record held by a verified file, linked as a whole to the one verified file beside it whose name its name extends";

/// Submit the statements that link suggestion `s` proposes, with its
/// provenance, all in one atomic section. The caller has found `s` with
/// `find`. If a line no longer resolves, nothing is recorded, and the
/// suggestion is stale: a conflict that gives the reasons.
pub fn link(conn: &Connection, s: &Suggestion) -> Result<Vec<links::Accepted>> {
    let Action::LinkStatements { statements } = &s.action else {
        return Err(Error::Invalid("this suggestion does not propose link statements".into()));
    };
    let tx = crate::catalog::atomic(conn)?;
    let prov = record_provenance(&tx, s, None)?;
    let submitter = serde_json::json!({
        "name": SIDECAR_ADVISOR, "version": ADVISOR_VERSION.to_string(), "configuration": SIDECAR_CONFIGURATION,
    });
    let mut accepted = Vec::new();
    let mut stale = Vec::new();
    for p in statements {
        let header = serde_json::json!({"filestore_links": 1, "manifest": p.manifest, "submitter": submitter, "base": p.base});
        let text = format!("{header}\n{}\n", serde_json::json!({"path": p.path}));
        match links::submit_as(&tx, &text, Some(prov))? {
            Submission::Accepted(a) => accepted.push(a),
            Submission::Rejected(r) => {
                let why: Vec<String> = r.failures.iter().map(|f| format!("{}: {}", f.reason, f.message)).collect();
                stale.push(format!("{} with {}: {}", at_base(&p.base, &p.path), p.manifest, why.join("; ")));
            }
        }
    }
    if !stale.is_empty() {
        return Err(Error::Conflict(format!(
            "this suggestion is stale, and nothing was recorded: {} no longer {}: {}; review the current suggestions",
            plural(stale.len(), "statement", "statements"),
            if stale.len() == 1 { "resolves" } else { "resolve" },
            stale.join("; ")
        )));
    }
    tx.commit()?;
    Ok(accepted)
}

/// `/base/path` for display.
fn at_base(base: &str, path: &str) -> String {
    if base.is_empty() { format!("/{path}") } else { format!("/{base}/{path}") }
}

impl Ctx<'_> {
    fn blob(&self, id: Option<i64>) -> String {
        id.and_then(|i| self.blob_public.get(&i).cloned()).unwrap_or_else(|| "?".into())
    }

    /// Verify/Check targets for a set of file occurrences: a directory with
    /// depth 0 when every current file in it is included, else the files.
    fn compact(&self, files: &[i64]) -> Vec<Target> {
        let mut by_dir: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
        for f in files {
            if let Some(p) = self.current[f].parent {
                by_dir.entry(p).or_default().push(*f);
            }
        }
        let mut files_in: HashMap<i64, usize> = HashMap::new();
        for c in self.current.values() {
            if c.kind.as_deref() == Some("file")
                && !c.boundary
                && let Some(p) = c.parent
            {
                *files_in.entry(p).or_default() += 1;
            }
        }
        let mut targets = Vec::new();
        for (dir, members) in by_dir {
            if members.len() >= 2 && files_in.get(&dir) == Some(&members.len()) {
                targets.push(Target {
                    path: pathenc::encode(&self.current[&dir].path),
                    kind: TargetKind::Dir,
                    depth: Some(0),
                    compare_blob: None,
                    manifests: Vec::new(),
                });
            } else {
                for f in members {
                    targets.push(Target {
                        path: pathenc::encode(&self.current[&f].path),
                        kind: TargetKind::File,
                        depth: None,
                        compare_blob: None,
                        manifests: Vec::new(),
                    });
                }
            }
        }
        targets
    }

    fn files_where(&self, pred: impl Fn(&Cur) -> bool) -> Vec<i64> {
        let mut v: Vec<i64> = self
            .current
            .iter()
            .filter(|(_, c)| c.kind.as_deref() == Some("file") && !c.boundary && pred(c))
            .map(|(id, _)| *id)
            .collect();
        v.sort_by(|a, b| self.current[a].path.cmp(&self.current[b].path));
        v
    }

    fn evidence(&self, ids: &[i64], detail: impl Fn(&Cur) -> String) -> Vec<Evidence> {
        ids.iter()
            .map(|id| {
                let c = &self.current[id];
                Evidence {
                    path: pathenc::encode(&c.path),
                    detail: detail(c),
                }
            })
            .collect()
    }
}

fn read_failures(ctx: &Ctx) -> Option<Suggestion> {
    let ids = ctx.files_where(|c| c.issue.is_some());
    if ids.is_empty() {
        return None;
    }
    let evidence = ctx.evidence(&ids, |c| {
        format!(
            "{}{}",
            c.issue.as_deref().unwrap_or(""),
            c.issue_detail.as_deref().map(|d| format!(": {d}")).unwrap_or_default()
        )
    });
    let causes: std::collections::BTreeSet<&str> = ids
        .iter()
        .filter_map(|id| ctx.current[id].issue_detail.as_deref())
        .filter_map(|d| ["EACCES", "EPERM", "EIO", "ENOENT"].into_iter().find(|c| d.contains(c)))
        .collect();
    let causes = if causes.is_empty() {
        String::new()
    } else {
        format!(" ({})", causes.into_iter().collect::<Vec<_>>().join(", "))
    };
    Some(make(
        "read-failures",
        priority::READ_FAILURES,
        format!("Retry {}{causes}", plural(ids.len(), "file whose last read failed", "files whose last read failed")),
        "The most recent read of these files was unreadable, unstable, or could not confirm the file's location.",
        "Earlier evidence is still shown as last-known; an access failure says nothing about the content. Fix permissions first if the cause is EACCES.",
        "Re-establishes the current content and location of each file.",
        Action::scan(Operation::Verify, ctx.compact(&ids)),
        evidence,
        ctx.seq,
    ))
}

fn changed_content(ctx: &Ctx) -> Option<Suggestion> {
    let ids = ctx.files_where(|c| c.content == "changed" && c.issue.is_none());
    if ids.is_empty() {
        return None;
    }
    let evidence = ctx.evidence(&ids, |c| format!("ruled out {}", ctx.blob(c.blob)));
    Some(make(
        "changed-content",
        priority::CHANGED_CONTENT,
        format!("Verify {}", plural(ids.len(), "file whose content changed", "files whose content changed")),
        "A stable, location-confirmed size or sample comparison ruled out the previously recorded content at these locations.",
        "Their current content is unidentified. The earlier Blobs keep their tags and revisions.",
        "Identifies the new content (possibly suggesting a new revision).",
        Action::scan(Operation::Verify, ctx.compact(&ids)),
        evidence,
        ctx.seq,
    ))
}

fn modified_files(ctx: &Ctx) -> Vec<Suggestion> {
    let mut out = Vec::new();
    let sized = ctx.files_where(|c| c.modified_size && c.issue.is_none());
    if !sized.is_empty() {
        let evidence = ctx.evidence(&sized, |c| format!("size differs from when {} was established", ctx.blob(c.blob)));
        out.push(make(
            "modified-files",
            priority::MODIFIED_SIZE,
            format!("Verify {}", plural(sized.len(), "file whose size changed", "files whose size changed")),
            "Inventory saw a different size than the read that established their content.",
            "The size came from a directory listing, not a stable handle, so it is a strong hint rather than proof.",
            "Identifies the current content.",
            Action::scan(Operation::Verify, ctx.compact(&sized)),
            evidence,
            ctx.seq,
        ));
    }
    let touched = ctx.files_where(|c| c.modified_any && !c.modified_size && c.issue.is_none());
    if !touched.is_empty() {
        let evidence = ctx.evidence(&touched, |c| format!("timestamps differ since {} was established", ctx.blob(c.blob)));
        out.push(make(
            "modified-files",
            priority::MODIFIED_TIMES,
            format!("Check {}", plural(touched.len(), "file modified since its content was established", "files modified since their content was established")),
            "Their modification or change time differs from the read that established their content. Metadata alone does not prove a content change.",
            "A sample match will only make the expected content plausible; changes outside the sampled blocks can be missed.",
            "Detects most content changes cheaply; mismatches lead to a Verify suggestion.",
            Action::scan(Operation::Check, ctx.compact(&touched)),
            evidence,
            ctx.seq,
        ));
    }
    out
}

fn listing_gaps(ctx: &Ctx, epoch: i64, exclude: &HashSet<i64>) -> Result<Vec<Suggestion>> {
    let mut replaced: HashSet<i64> = HashSet::new();
    let mut stmt = ctx.conn.prepare(
        "SELECT DISTINCT location_id FROM occurrences
         WHERE epoch_id = ?1 AND end_reason IN ('replaced', 'type_changed', 'continuity_unresolved')",
    )?;
    for row in stmt.query_map([epoch], |r| r.get::<_, i64>(0))? {
        replaced.insert(row?);
    }
    let mut unknown: Vec<(i64, String)> = Vec::new();
    let mut stale: Vec<(i64, String)> = Vec::new();
    for (id, c) in &ctx.current {
        if c.kind.as_deref() != Some("dir") || c.boundary || exclude.contains(id) {
            continue;
        }
        if let Some(issue) = &c.listing_issue {
            stale.push((*id, format!("last listing attempt failed: {issue}")));
        } else if !c.listed {
            let why = if replaced.contains(&c.location) {
                "a different directory now occupies this path; its entries are unknown"
            } else {
                "never listed"
            };
            unknown.push((*id, why.into()));
        } else if c.listing_stale {
            stale.push((*id, "the directory changed since its last complete listing".into()));
        }
    }
    let mut out = Vec::new();
    for (list, depth, title, reason, priority) in [
        (
            &mut unknown,
            None,
            "whose entries are unknown",
            "These directories were seen but never listed (or were replaced), so their contents are unknown, not empty.",
            priority::LISTING_GAPS,
        ),
        (
            &mut stale,
            Some(0),
            "whose listings are stale or failed",
            "These directories changed since their last complete listing, or the last attempt failed; their current names are not established.",
            priority::LISTING_GAPS,
        ),
    ] {
        if list.is_empty() {
            continue;
        }
        list.sort_by(|a, b| ctx.current[&a.0].path.cmp(&ctx.current[&b.0].path));
        let targets: Vec<Target> = list
            .iter()
            .map(|(id, _)| Target {
                path: pathenc::encode(&ctx.current[id].path),
                kind: TargetKind::Dir,
                depth,
                compare_blob: None,
                manifests: Vec::new(),
            })
            .collect();
        let targets = scan::normalize_targets(&targets).unwrap_or(targets);
        let evidence: Vec<Evidence> = list
            .iter()
            .map(|(id, d)| Evidence {
                path: pathenc::encode(&ctx.current[id].path),
                detail: d.clone(),
            })
            .collect();
        out.push(make(
            "listing-gaps",
            priority,
            format!("Inventory {} {title}", plural(list.len(), "directory", "directories")),
            reason,
            "Inventory reads names and metadata only; files found there will still need Verify.",
            "Establishes complete listing coverage for these directories.",
            Action::scan(Operation::Inventory, targets),
            evidence,
            ctx.seq,
        ));
    }
    Ok(out)
}

fn unidentified(ctx: &Ctx, exclude: &HashSet<i64>) -> Option<Suggestion> {
    let ids = ctx.files_where(|c| c.content == "unidentified" && c.issue.is_none());
    let ids: Vec<i64> = ids.into_iter().filter(|i| !exclude.contains(i)).collect();
    if ids.is_empty() {
        return None;
    }
    let evidence = ctx.evidence(&ids, |c| match c.prev_blob {
        Some(p) => format!("never read since it appeared; {} was verified at this path before", ctx.blob(Some(p))),
        None => "never fully read at this location".into(),
    });
    Some(make(
        "unidentified-files",
        priority::UNIDENTIFIED_FILES,
        format!("Verify {}", plural(ids.len(), "unidentified file", "unidentified files")),
        "These files were inventoried but have never been fully read at their current location, so their content is unknown.",
        "Until verified they cannot be tagged or used as revisions. Large files take time to hash.",
        "Exact content identity (Blob) and verified presence at these locations.",
        Action::scan(Operation::Verify, ctx.compact(&ids)),
        evidence,
        ctx.seq,
    ))
}

fn plausible_only(ctx: &Ctx) -> Option<Suggestion> {
    let ids = ctx.files_where(|c| file_status(&c.content, c.modified_any) == "plausible" && c.issue.is_none());
    if ids.is_empty() {
        return None;
    }
    let evidence = ctx.evidence(&ids, |c| match c.verified_at {
        Some(_) => format!("sampled as {} after a metadata change", ctx.blob(c.blob)),
        None => format!("sampled as {}; never fully read at this occurrence", ctx.blob(c.blob)),
    });
    Some(make(
        "plausible-only",
        priority::PLAUSIBLE_ONLY,
        format!("Verify {} known only by sample match", plural(ids.len(), "file", "files")),
        "Their content matched the sampled blocks of previously verified content, for example after a restore, a replacement, or a metadata change, but has not been fully read since.",
        "Plausible is not verified: changes outside the sampled blocks would be missed. This is optional when that risk is acceptable.",
        "Exact verification at these locations.",
        Action::scan(Operation::Verify, ctx.compact(&ids)),
        evidence,
        ctx.seq,
    ))
}

fn overdue(ctx: &Ctx) -> Option<Suggestion> {
    let cutoff = now_ms() - ctx.horizon_days * DAY_MS;
    let ids = ctx.files_where(|c| {
        file_status(&c.content, c.modified_any) == "verified" && c.issue.is_none() && c.verified_at.is_some_and(|v| v < cutoff)
    });
    if ids.is_empty() {
        return None;
    }
    let evidence = ctx.evidence(&ids, |c| format!("last verified as {}", ctx.blob(c.blob)));
    Some(make(
        "overdue",
        priority::OVERDUE,
        format!(
            "Re-verify {} last verified more than {} days ago",
            plural(ids.len(), "file", "files"),
            ctx.horizon_days
        ),
        "Their last verification is older than the verification horizon. Overdue does not mean absent or corrupt.",
        "Sample checks since then do not renew a verification.",
        "Renews exact verification at these locations.",
        Action::scan(Operation::Verify, ctx.compact(&ids)),
        evidence,
        ctx.seq,
    ))
}

/// Verified files whose content lacks a thumbnail, once thumbnails are in
/// use: a Verify that names the thumbnail extractor. IMPLEMENTATION.md 1.11
/// gives the rules.
fn thumbnail_backfill(ctx: &Ctx) -> Result<Option<Suggestion>> {
    let conn = ctx.conn;
    // A catalog without a single thumbnail result does not use them.
    let in_use: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM derived_metadata WHERE extractor = ?1)",
        [thumbnail::NAME],
        |r| r.get(0),
    )?;
    if !in_use {
        return Ok(None);
    }
    let config = thumbnail::default_config();
    // Content with a result under the default configuration, of any
    // version: another build of a tool is another version, and must not
    // make every thumbnail look missing.
    let mut stmt = conn.prepare("SELECT DISTINCT blob_id FROM derived_metadata WHERE extractor = ?1 AND config = ?2")?;
    let done: HashSet<i64> =
        stmt.query_map(params![thumbnail::NAME, config], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    // The format of each Blob by the current `sniff`, and its size: what
    // the extractor decides from. Content without such a result has no
    // known format until it is read again.
    let mut stmt = conn.prepare(
        "SELECT d.blob_id, d.payload, b.size FROM derived_metadata d JOIN blobs b ON b.id = d.blob_id
         WHERE d.extractor = 'sniff' AND d.version = ?1",
    )?;
    let mut applicable: HashMap<i64, String> = HashMap::new();
    for row in stmt.query_map([Sniff::default().version()], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
    })? {
        let (blob, payload, size) = row?;
        let format: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
        if thumbnail::applies(size.max(0) as u64, format["format"].as_str()) {
            applicable.insert(blob, crate::query::format_label(&payload));
        }
    }
    // One verified file per content that lacks a thumbnail and could have one.
    let mut seen = HashSet::new();
    let files = ctx.files_where(|c| {
        file_status(&c.content, c.modified_any) == "verified"
            && c.issue.is_none()
            && c.blob.is_some_and(|b| !done.contains(&b) && applicable.contains_key(&b))
    });
    let files: Vec<i64> = files.into_iter().filter(|f| seen.insert(ctx.current[f].blob)).collect();
    // The most recent failed attempt under the default configuration, by
    // Blob. A failed run stores no result, so without this the same
    // content would be proposed for ever. The current identity is the one
    // the most recently started thumbnail Verify recorded; a Blob that
    // failed under it is proposed again once a thumbnail Verify has run
    // under another, for example after a missing tool was installed.
    let current: Option<String> = conn
        .query_row(
            "SELECT json_extract(x.value, '$.version') FROM scans s, json_each(s.policy, '$.extractors') x
             WHERE s.started_at IS NOT NULL AND json_extract(x.value, '$.name') = ?1
             ORDER BY s.started_at DESC, s.id DESC LIMIT 1",
            [thumbnail::NAME],
            |r| r.get(0),
        )
        .optional()?;
    let mut stmt = conn.prepare(
        "SELECT blob_id, version, code FROM extractor_failures
         WHERE extractor = ?1 AND converter_id IS NULL AND config = ?2 ORDER BY id",
    )?;
    let mut failed: HashMap<i64, (String, String)> = HashMap::new();
    for row in stmt.query_map(params![thumbnail::NAME, config], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))? {
        let (blob, last) = row?;
        failed.insert(blob, last);
    }
    let blob_of = |f: &i64| ctx.current[f].blob.expect("a verified file has a Blob");
    let mut ids = Vec::new();
    let mut left_out = 0;
    for f in files {
        if failed.get(&blob_of(&f)).is_some_and(|(version, _)| Some(version) == current.as_ref()) {
            left_out += 1;
            continue;
        }
        ids.push(f);
    }
    if ids.is_empty() {
        return Ok(None);
    }
    let evidence = ctx.evidence(&ids, |c| {
        let blob = c.blob.expect("a verified file has a Blob");
        let format = &applicable[&blob];
        match failed.get(&blob) {
            Some((_, code)) => format!("{format}; the last attempt failed ({code}) with tools that have changed since"),
            None => format!("{format}; {} has no thumbnail", ctx.blob(Some(blob))),
        }
    });
    let left_out = if left_out == 0 {
        String::new()
    } else {
        format!(
            " Left out: {} whose last attempt failed with the tools of the latest thumbnail Verify; they are proposed again after the next Verify with thumbnails that runs with changed tools.",
            plural(left_out, "file", "files")
        )
    };
    let default: Value = serde_json::from_str(&config)?;
    Ok(Some(make(
        "thumbnail-backfill",
        priority::THUMBNAIL_BACKFILL,
        format!("Verify {} whose content lacks a thumbnail", plural(ids.len(), "file", "files")),
        "Thumbnails are in use in this catalog, and these verified files hold an image, a PDF, or audio or video whose content has none, for example because it was verified without asking for thumbnails.",
        &format!(
            "The Verify reads each file in full again; the thumbnail tools run only for content that still has none. Audio without a cover gives no image.{left_out}"
        ),
        "Makes a thumbnail of each file's content, stored in the catalog.",
        Action::Scan {
            operation: Operation::Verify,
            targets: ctx.compact(&ids),
            extractors: vec![ExtractorRequest {
                name: thumbnail::NAME.into(),
                config: default,
            }],
            bundle: None,
        },
        evidence,
        ctx.seq,
    )))
}

/// Keeps bundle checks current. For each current bundle and each base where
/// it was declared or checked: a bundle Check where a publication after
/// its latest check there (or, without one, after its declaration)
/// changed what the catalog holds about a file at its paths; else a bundle
/// Verify where that check is unresolved, unless nothing of the bundle is
/// at the base any more. IMPLEMENTATION.md 1.11 gives the rules.
fn bundle_checks(ctx: &Ctx, epoch: i64) -> Result<Vec<Suggestion>> {
    let conn = ctx.conn;
    // Current bundles, each with the publication its declaration follows:
    // the one its paths were resolved against, or for a statement that
    // named every Blob, the last one before it was accepted.
    let mut stmt = conn.prepare(
        "SELECT s.id, s.public_id, s.base, s.submitter_name,
                coalesce(s.evaluated_seq, (SELECT max(c.publication_seq) FROM scans c
                                           WHERE c.publication_seq IS NOT NULL AND c.finished_at <= s.created_at), 0)
         FROM link_statements s
         WHERE s.is_bundle AND s.withdrawn_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM link_statements n WHERE n.replaces_statement_id = s.id)
         ORDER BY s.id",
    )?;
    #[allow(clippy::type_complexity)]
    let current: Vec<(i64, String, Option<Vec<u8>>, String, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for (row, id, declared, submitter, declared_seq) in current {
        let checks = bundles::latest_checks(conn, row)?;
        let mut bases: Vec<(Vec<u8>, Option<&bundles::CheckSummary>)> = Vec::new();
        if let Some(b) = &declared {
            bases.push((b.clone(), checks.iter().find(|c| c.base == pathenc::encode(b))));
        }
        for c in &checks {
            let b = pathenc::decode_relative(&c.base)?;
            if declared.as_ref() != Some(&b) {
                bases.push((b, Some(c)));
            }
        }
        let short = &id[..id.len().min(13)];
        for (base, check) in bases {
            // The user dismissed the check here: nothing is proposed.
            if check.is_some_and(|c| c.dismissed) {
                continue;
            }
            let shown = pathenc::encode(&base);
            let at = format!("/{shown}");
            let target = vec![Target {
                path: shown.clone(),
                kind: TargetKind::Dir,
                depth: None,
                compare_blob: None,
                manifests: Vec::new(),
            }];
            let since = check.map_or(declared_seq, |c| c.publication_seq);
            let newer = match check {
                Some(c) => c.newer_evidence,
                None => bundles::newer_evidence(conn, row, &base, since)?,
            };
            if newer {
                let evidence = bundles::newer_at(conn, row, &base, since)?
                    .into_iter()
                    .map(|seen| Evidence {
                        path: pathenc::encode(&seen.path),
                        detail: match seen.ended_seq.filter(|e| *e > since) {
                            Some(e) => format!("gone since publication #{e}: {}", ended_why(seen.end_reason.as_deref())),
                            None if seen.first_seq > since => format!("a new file here since publication #{}", seen.first_seq),
                            None => format!("changed in publication #{}", seen.changed_seq),
                        },
                    })
                    .collect();
                let reason = match check {
                    Some(_) => format!(
                        "Scans published after the latest check of this bundle at {at} (publication #{since}) changed what the catalog holds about files at its paths there, so that check may be out of date. Bundle by {submitter}."
                    ),
                    None => format!(
                        "Scans published after this bundle was declared (publication #{since}) changed what the catalog holds about files at its paths under {at}, where it was declared and never checked. Bundle by {submitter}."
                    ),
                };
                out.push(make(
                    "bundle-checks",
                    priority::BUNDLE_CHECKS,
                    format!("Check the bundle {short} at {at}: its files changed since its {}", if check.is_some() { "latest check" } else { "declaration" }),
                    &reason,
                    "What changed may be metadata only, a timestamp or a permission: whether the content did is what the Check finds out. A Check samples files over 1 MiB, which then match only plausibly.",
                    &format!("Records the bundle's state at {at} as of now, with the paths that changed or are missing and the files it does not list."),
                    Action::Scan {
                        operation: Operation::Check,
                        targets: target,
                        extractors: Vec::new(),
                        bundle: Some(id.clone()),
                    },
                    evidence,
                    ctx.seq,
                ));
                continue;
            }
            let Some(c) = check.filter(|c| c.state == "unresolved") else { continue };
            // Nothing of the bundle is here any more, and a check since has
            // found nothing (a base that is gone cannot be listed, so its
            // paths are unresolved, not missing): no scan can decide more.
            if !bundles::occurs_at(conn, row, &base, epoch)? {
                continue;
            }
            // While the catalog shows the base unlistable (gone, or its
            // listing failed), a Verify of it would change nothing; the
            // `listing-gaps` advisor proposes the Inventory that settles
            // it. Once a scan has listed the base, the Verify is proposed;
            // once a listing above shows it gone, the files that ended are
            // newer evidence (above).
            if !bundles::base_listable(conn, &base, epoch)? {
                continue;
            }
            let evidence = bundles::unresolved_paths(conn, c.scan)?
                .into_iter()
                .map(|(rel, reason)| Evidence {
                    path: if shown.is_empty() { rel } else { format!("{shown}/{rel}") },
                    detail: reason.unwrap_or_else(|| "unresolved".into()),
                })
                .collect();
            out.push(make(
                "bundle-checks",
                priority::BUNDLE_CHECKS,
                format!("Verify the bundle {short} at {at}: its latest check is unresolved"),
                &format!(
                    "The latest check of this bundle at {at} (scan #{}) could not decide every path: a read failed or was unstable, a location could not be confirmed, or a directory was not listed usably. Nothing was found changed or missing. Bundle by {submitter}.",
                    c.scan
                ),
                "A Verify reads every file of the bundle in full. A file that cannot be read, for lack of access for example, stays unresolved until that is fixed.",
                &format!("Establishes the bundle's state at {at}: intact, or damaged with the paths that changed or are missing."),
                Action::Scan {
                    operation: Operation::Verify,
                    targets: target,
                    extractors: Vec::new(),
                    bundle: Some(id.clone()),
                },
                evidence,
                ctx.seq,
            ));
        }
    }
    Ok(out)
}

/// Why an occurrence ended, in words.
fn ended_why(reason: Option<&str>) -> &str {
    match reason {
        Some("absent_in_listing") => "absent from a complete listing of its directory",
        Some("ancestor_ended") => "a directory above it was removed or replaced",
        Some("replaced") => "another object took its place",
        Some("type_changed") => "something of another type took its place",
        Some("continuity_unresolved") => "its continuity could not be established",
        Some(other) => other,
        None => "ended",
    }
}

/// Ended occurrences whose inode now appears at another location.
fn possible_moves(ctx: &Ctx, epoch: i64) -> Result<(Vec<Suggestion>, HashSet<i64>, HashSet<i64>)> {
    let by_ino: HashMap<(i64, &str), Vec<i64>> = {
        let mut m: HashMap<(i64, &str), Vec<i64>> = HashMap::new();
        for (id, c) in &ctx.current {
            if let (Some(ino), Some(kind)) = (c.ino, c.kind.as_deref()) {
                m.entry((ino, kind)).or_default().push(*id);
            }
        }
        m
    };
    let mut stmt = ctx.conn.prepare(
        "SELECT l.path, o.kind, o.ino, o.ended_seq, o.verified_blob_id, o.location_id
         FROM occurrences o JOIN locations l ON l.id = o.location_id
         WHERE o.epoch_id = ?1 AND o.end_reason IN ('absent_in_listing', 'ancestor_ended') AND o.ino IS NOT NULL
         ORDER BY o.id DESC",
    )?;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(Vec<u8>, String, i64, i64, Option<i64>, i64)> = stmt
        .query_map([epoch], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut files: Vec<(i64, Evidence)> = Vec::new();
    let mut dirs: Vec<(i64, Evidence)> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    for (old_path, kind, ino, ended_seq, blob, old_loc) in rows {
        let Some(cands) = by_ino.get(&(ino, kind.as_str())) else { continue };
        for cand in cands {
            let c = &ctx.current[cand];
            if c.location == old_loc || c.first_seq < ended_seq || !seen.insert(*cand) {
                continue;
            }
            let old = pathenc::encode(&old_path);
            if kind == "file" && c.content == "unidentified" && c.issue.is_none() {
                let was = blob.map(|b| format!("; it was verified there as {}", ctx.blob(Some(b)))).unwrap_or_default();
                files.push((
                    *cand,
                    Evidence {
                        path: pathenc::encode(&c.path),
                        detail: format!("may be the former {old} (same inode {ino}){was}"),
                    },
                ));
            } else if kind == "dir" && !c.listed && !c.boundary {
                dirs.push((
                    *cand,
                    Evidence {
                        path: pathenc::encode(&c.path),
                        detail: format!("may be the former {old} (same inode {ino})"),
                    },
                ));
            }
        }
    }
    let mut out = Vec::new();
    let moved_files: HashSet<i64> = files.iter().map(|f| f.0).collect();
    let moved_dirs: HashSet<i64> = dirs.iter().map(|d| d.0).collect();
    if !files.is_empty() {
        let ids: Vec<i64> = files.iter().map(|f| f.0).collect();
        out.push(make(
            "possible-moves",
            priority::MOVED_FILES,
            format!("Verify {} that may have moved", plural(files.len(), "file", "files")),
            "A file disappeared from a complete listing while an object with the same native identity appeared elsewhere.",
            "A matching inode suggests a move but establishes neither content nor continuity; nothing is transferred until the new location is verified.",
            "Verification recovers the existing Blob (with its tags and revisions) if the bytes are unchanged.",
            Action::scan(
                Operation::Verify,
                ids.iter()
                    .map(|id| Target {
                        path: pathenc::encode(&ctx.current[id].path),
                        kind: TargetKind::File,
                        depth: None,
                        compare_blob: None,
                        manifests: Vec::new(),
                    })
                    .collect(),
            ),
            files.into_iter().map(|f| f.1).collect(),
            ctx.seq,
        ));
    }
    if !dirs.is_empty() {
        out.push(make(
            "possible-moves",
            priority::MOVED_DIRS,
            format!("Inventory {} that may have been renamed", plural(dirs.len(), "directory", "directories")),
            "A directory disappeared from a complete listing while a directory with the same native identity appeared elsewhere.",
            "The old listing and descendants are not transplanted to the new path; it needs fresh enumeration.",
            "Establishes the contents of the new location.",
            Action::scan(
                Operation::Inventory,
                dirs.iter()
                    .map(|d| Target {
                        path: pathenc::encode(&ctx.current[&d.0].path),
                        kind: TargetKind::Dir,
                        depth: None,
                        compare_blob: None,
                        manifests: Vec::new(),
                    })
                    .collect(),
            ),
            dirs.into_iter().map(|d| d.1).collect(),
            ctx.seq,
        ));
    }
    Ok((out, moved_files, moved_dirs))
}

struct RevInfo {
    revision: String,
    label: Option<String>,
    lineage: String,
    lineage_title: String,
}

/// Latest live revision per Blob, with any other Lineages containing it.
fn revisions_by_blob(conn: &Connection) -> Result<HashMap<i64, Vec<RevInfo>>> {
    let mut out: HashMap<i64, Vec<RevInfo>> = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT r.blob_id, r.public_id, r.label, l.public_id, l.title FROM revisions r
         JOIN lineages l ON l.id = r.lineage_id
         WHERE r.tombstoned_at IS NULL AND l.tombstoned_at IS NULL ORDER BY r.id DESC",
    )?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            RevInfo {
                revision: r.get(1)?,
                label: r.get(2)?,
                lineage: r.get(3)?,
                lineage_title: r.get(4)?,
            },
        ))
    })? {
        let (b, info) = row?;
        out.entry(b).or_default().push(info);
    }
    Ok(out)
}

fn display_name(path: &[u8]) -> String {
    pathenc::display(pathenc::file_name(path))
}

fn stem(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 6 => &name[..i],
        _ => name,
    }
}

/// A location verified as A and later as B: propose B as a revision after A.
fn lineage_successors(ctx: &Ctx) -> Result<Vec<Suggestion>> {
    let conn = ctx.conn;
    let mut stmt = conn.prepare(
        "SELECT r.location_id, x.recognized_blob_id, x.finished_at
         FROM reads r JOIN read_results x ON x.read_id = r.id JOIN scans s ON s.id = r.scan_id
         WHERE x.content = 'full_recognition' AND x.location_check = 'confirmed' AND s.publication_seq IS NOT NULL
           AND r.location_id IN (
               SELECT r2.location_id FROM reads r2 JOIN read_results x2 ON x2.read_id = r2.id
               WHERE x2.content = 'full_recognition' AND x2.location_check = 'confirmed'
               GROUP BY r2.location_id HAVING count(DISTINCT x2.recognized_blob_id) >= 2)
         ORDER BY s.publication_seq, x.end_order",
    )?;
    let mut history: BTreeMap<i64, Vec<(i64, i64)>> = BTreeMap::new();
    for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))? {
        let (loc, blob, at) = row?;
        let h = history.entry(loc).or_default();
        if h.last().map(|l| l.0) != Some(blob) {
            h.push((blob, at));
        }
    }
    if history.is_empty() {
        return Ok(Vec::new());
    }
    let revs = revisions_by_blob(conn)?;
    let mut parents_of: HashMap<i64, HashSet<i64>> = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT c.blob_id, p.blob_id FROM revision_parents rp
         JOIN revisions c ON c.id = rp.revision_id JOIN revisions p ON p.id = rp.parent_id
         WHERE c.tombstoned_at IS NULL",
    )?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))? {
        let (c, p) = row?;
        parents_of.entry(c).or_default().insert(p);
    }
    let by_location: HashMap<i64, &Cur> = ctx.current.values().map(|c| (c.location, c)).collect();
    let mut out = Vec::new();
    for (loc, h) in history {
        if h.len() < 2 {
            continue;
        }
        let (b, b_at) = h[h.len() - 1];
        let (a, a_at) = h[h.len() - 2];
        let Some(cur) = by_location.get(&loc) else { continue };
        if file_status(&cur.content, cur.modified_any) != "verified" || cur.blob != Some(b) {
            continue;
        }
        if parents_of.get(&b).is_some_and(|ps| ps.contains(&a)) {
            continue;
        }
        let name = display_name(&cur.path);
        let path = pathenc::encode(&cur.path);
        let evidence = vec![Evidence {
            path: path.clone(),
            detail: format!(
                "verified as {} at {}, later as {} at {}",
                ctx.blob(Some(a)),
                fmt_time(a_at),
                ctx.blob(Some(b)),
                fmt_time(b_at)
            ),
        }];
        let label = |at: i64| Some(format!("as verified {}", fmt_time(at).trim_end_matches(" UTC")));
        let new_rev = ProposedRevision {
            blob: ctx.blob(Some(b)),
            label: label(b_at),
            path: path.clone(),
        };
        let (action, uncertainty) = match revs.get(&a).and_then(|v| v.first()) {
            Some(r) => {
                let others = revs[&a].len() - 1;
                (
                    Action::AddRevision {
                        lineage: r.lineage.clone(),
                        lineage_title: r.lineage_title.clone(),
                        parent: r.revision.clone(),
                        parent_label: r.label.clone(),
                        revision: new_rev,
                    },
                    if others > 0 {
                        format!("The earlier content also appears in {others} other revision(s); choose the relevant Lineage before accepting.")
                    } else {
                        "Same path does not imply the same document; review before recording the relationship.".into()
                    },
                )
            }
            None => (
                Action::CreateLineage {
                    title: stem(&name).to_string(),
                    revisions: vec![
                        ProposedRevision {
                            blob: ctx.blob(Some(a)),
                            label: label(a_at),
                            path: path.clone(),
                        },
                        new_rev,
                    ],
                },
                "Same path does not imply the same document; review before recording the relationship.".into(),
            ),
        };
        out.push(make(
            "lineage-successor",
            priority::LINEAGE_SUCCESSOR,
            format!("Review recording the new content of {name} as a later revision"),
            "This location was verified with one content and later with different content.",
            &uncertainty,
            "Records that the newer Blob is a revision of the older one; tags stay on their Blobs.",
            action,
            evidence,
            ctx.seq,
        ));
    }
    out.truncate(50);
    Ok(out)
}

/// Group key for filenames that differ only in digits or bracketed parts.
pub fn sequence_key(name: &str) -> Option<String> {
    let (base, ext) = match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 6 && name[i + 1..].chars().all(|c| c.is_ascii_alphanumeric()) => {
            (&name[..i], name[i + 1..].to_ascii_lowercase())
        }
        _ => (name, String::new()),
    };
    let mut depth = 0usize;
    let mut kept = String::new();
    for c in base.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => kept.push(c),
            _ => {}
        }
    }
    let mut key = String::new();
    let mut prev_digit = false;
    for c in kept.to_lowercase().chars() {
        if c.is_ascii_digit() {
            if !prev_digit {
                key.push('#');
            }
            prev_digit = true;
        } else {
            prev_digit = false;
            key.push(if c.is_whitespace() { ' ' } else { c });
        }
    }
    let key: String = key.split_whitespace().collect::<Vec<_>>().join(" ");
    let key = key.trim_matches(|c: char| c == '-' || c == '_' || c == '.' || c == ',' || c == ' ');
    // Generic stems such as `IMG_#`, `DSC#`, or `file#` mark series, not versions.
    if key.chars().filter(|c| c.is_alphabetic()).count() < 6 {
        return None;
    }
    Some(format!("{key}.{ext}"))
}

/// Natural ordering: digit runs compare numerically.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    fn runs(s: &str) -> Vec<(bool, &str)> {
        let mut out = Vec::new();
        let mut start = 0;
        let bytes = s.as_bytes();
        for i in 1..=bytes.len() {
            if i == bytes.len() || bytes[i].is_ascii_digit() != bytes[start].is_ascii_digit() {
                out.push((bytes[start].is_ascii_digit(), &s[start..i]));
                start = i;
            }
        }
        out
    }
    let (ra, rb) = (runs(a), runs(b));
    for (x, y) in ra.iter().zip(&rb) {
        let o = match (x.0, y.0) {
            (true, true) => {
                let (tx, ty) = (x.1.trim_start_matches('0'), y.1.trim_start_matches('0'));
                tx.len().cmp(&ty.len()).then_with(|| tx.cmp(ty))
            }
            _ => x.1.to_lowercase().cmp(&y.1.to_lowercase()),
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    ra.len().cmp(&rb.len())
}

fn name_sequences(ctx: &Ctx) -> Result<Vec<Suggestion>> {
    let revs = revisions_by_blob(ctx.conn)?;
    let mut groups: BTreeMap<(i64, String), Vec<i64>> = BTreeMap::new();
    for (id, c) in &ctx.current {
        if c.kind.as_deref() != Some("file") || file_status(&c.content, c.modified_any) != "verified" {
            continue;
        }
        let Some(parent) = c.parent else { continue };
        let name = display_name(&c.path);
        if let Some(key) = sequence_key(&name) {
            groups.entry((parent, key)).or_default().push(*id);
        }
    }
    let mut out = Vec::new();
    for ((_, _), mut members) in groups {
        let blobs: HashSet<Option<i64>> = members.iter().map(|m| ctx.current[m].blob).collect();
        // Large groups are numbered series (scans, photos, chapters), not versions.
        if blobs.len() < 2
            || blobs.len() > MAX_SEQUENCE
            || members.iter().any(|m| ctx.current[m].blob.is_some_and(|b| revs.contains_key(&b)))
        {
            continue;
        }
        members.sort_by(|a, b| natural_cmp(&display_name(&ctx.current[a].path), &display_name(&ctx.current[b].path)));
        // One revision per distinct Blob, in name order.
        let mut seen = HashSet::new();
        members.retain(|m| seen.insert(ctx.current[m].blob));
        let first = display_name(&ctx.current[&members[0]].path);
        let title = {
            let mut depth = 0usize;
            let t: String = stem(&first)
                .chars()
                .filter(|c| {
                    match c {
                        '(' | '[' => depth += 1,
                        ')' | ']' => {
                            depth = depth.saturating_sub(1);
                            return false;
                        }
                        _ => {}
                    }
                    depth == 0
                })
                .collect();
            t.trim().trim_end_matches(['-', ',', ' ']).trim().to_string()
        };
        let dir = pathenc::parent(&ctx.current[&members[0]].path).map(pathenc::display).unwrap_or_default();
        let revisions: Vec<ProposedRevision> = members
            .iter()
            .map(|m| {
                let c = &ctx.current[m];
                ProposedRevision {
                    blob: ctx.blob(c.blob),
                    label: Some(stem(&display_name(&c.path)).to_string()),
                    path: pathenc::encode(&c.path),
                }
            })
            .collect();
        let evidence = members
            .iter()
            .map(|m| {
                let c = &ctx.current[m];
                Evidence {
                    path: pathenc::encode(&c.path),
                    detail: format!("verified as {}", ctx.blob(c.blob)),
                }
            })
            .collect();
        out.push(make(
            "name-sequence",
            priority::NAME_SEQUENCE,
            format!("Review a possible revision sequence: {title} ({} files)", members.len()),
            &format!(
                "These verified files in {} have names that differ only in numbers or bracketed parts, which often marks versions of one document.",
                if dir.is_empty() { "the root directory".to_string() } else { dir }
            ),
            "A filename heuristic: they may be separate volumes or parts rather than revisions. The order is a natural sort of the names.",
            "Records the files' Blobs as a chain of revisions in a new Lineage.",
            Action::CreateLineage { title, revisions },
            evidence,
            ctx.seq,
        ));
    }
    out.truncate(100);
    Ok(out)
}

/// A name without its last extension, if it has one: the part before its
/// last dot, which is not its first byte.
fn without_extension(name: &[u8]) -> Option<&[u8]> {
    match name.iter().rposition(|&b| b == b'.') {
        Some(i) if i > 0 => Some(&name[..i]),
        _ => None,
    }
}

/// Whether a sidecar whose name without its last extension is `stem`
/// describes the file named `name`, by name (what `Names::described`
/// finds by lookup; this states the rule, and the tests hold the two
/// together): `name` without its last
/// extension, or `name` whole, equals `stem` or is a prefix of it that ends
/// at a dot. So `x.json`, `x.info.json`, and `x.mp4.json` each describe
/// `x.mp4`, and `x.json` does not describe `xy.mp4`. Bytes, case and all.
#[cfg_attr(not(test), allow(dead_code))]
fn describes(stem: &[u8], name: &[u8]) -> bool {
    examined(1);
    [without_extension(name), Some(name)]
        .into_iter()
        .flatten()
        .any(|n| !n.is_empty() && (stem == n || (stem.starts_with(n) && stem[n.len()] == b'.')))
}

thread_local! {
    /// Names the sidecar advisor has compared or looked up on this thread.
    static EXAMINED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn examined(n: usize) {
    EXAMINED.with(|e| e.set(e.get() + n));
}

/// How many names the sidecar advisor has compared with a sidecar's, or
/// looked up for one, on this thread: two lookups for each prefix of a
/// sidecar's stem, where comparing every file of its directory would be
/// one per file. For a test of its cost; not part of the API.
#[doc(hidden)]
pub fn sidecar_names_examined() -> usize {
    EXAMINED.with(|e| e.get())
}

/// The files of one directory by name, and by name without its last
/// extension: a sidecar's candidates are looked up, not compared with
/// every file, so a directory of many sidecars costs what its names do.
struct Names<'a> {
    whole: HashMap<&'a [u8], Vec<usize>>,
    stems: HashMap<&'a [u8], Vec<usize>>,
    /// Lookups made, for a test of the cost.
    lookups: usize,
}

impl<'a> Names<'a> {
    fn new(names: &[&'a [u8]]) -> Names<'a> {
        let mut out = Names { whole: HashMap::new(), stems: HashMap::new(), lookups: 0 };
        for (i, n) in names.iter().enumerate() {
            out.whole.entry(*n).or_default().push(i);
            if let Some(s) = without_extension(n) {
                out.stems.entry(s).or_default().push(i);
            }
        }
        out
    }

    /// The files that a sidecar whose name without its last extension is
    /// `stem` describes by name (`describes`), by index, sorted: those
    /// whose name, or name without its last extension, is `stem` or a
    /// prefix of it that ends at a dot. Two lookups per such prefix.
    fn described(&mut self, stem: &[u8]) -> Vec<usize> {
        let ends = stem.iter().enumerate().filter(|(i, b)| *i > 0 && **b == b'.').map(|(i, _)| i);
        let mut out = Vec::new();
        for end in ends.chain(std::iter::once(stem.len())) {
            let prefix = &stem[..end];
            self.lookups += 2;
            examined(2);
            out.extend(self.whole.get(prefix).into_iter().flatten());
            out.extend(self.stems.get(prefix).into_iter().flatten());
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// Sidecar manifests to link to the file beside them that they describe:
/// one suggestion per directory, for every manifest of one record held by
/// a verified file there whose name describes exactly one other current
/// regular file there that is no manifest itself, whatever its evidence,
/// when that file is verified and a path line names it now,
/// unless a current statement about the manifest links that file's Blob
/// already. IMPLEMENTATION.md 1.11 gives the rules.
fn sidecar_links(ctx: &Ctx, epoch: i64) -> Result<Vec<Suggestion>> {
    let conn = ctx.conn;
    // Every manifest by its Blob: its row, public ID, records, and how it
    // was rendered.
    let mut manifests: HashMap<i64, Vec<(i64, String, i64, String)>> = HashMap::new();
    let mut stmt = conn.prepare("SELECT blob_id, id, public_id, record_count, kind, name, version FROM manifests ORDER BY id")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let (kind, name, version): (String, String, String) = (r.get(4)?, r.get(5)?, r.get(6)?);
        let label = if kind == crate::manifest::Kind::Converter.as_str() { format!("converter {name} {version}") } else { name };
        manifests.entry(r.get(0)?).or_default().push((r.get(1)?, r.get(2)?, r.get(3)?, label));
    }
    drop(rows);
    if manifests.is_empty() {
        return Ok(Vec::new());
    }
    // The Blobs that current statements about each manifest link.
    let mut stmt = conn.prepare(
        "SELECT DISTINCT s.manifest_id, k.blob_id FROM manifest_links k JOIN link_statements s ON s.id = k.statement_id
         WHERE s.manifest_id IS NOT NULL AND s.withdrawn_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM link_statements n WHERE n.replaces_statement_id = s.id)",
    )?;
    let linked: HashSet<(i64, i64)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    // Every current regular file, by directory: a sidecar is ambiguous
    // when two of them match it by name, whatever their evidence.
    let mut by_dir: BTreeMap<Vec<u8>, Vec<i64>> = BTreeMap::new();
    for id in ctx.files_where(|_| true) {
        let c = &ctx.current[&id];
        if let Some(dir) = c.parent.and_then(|p| ctx.current.get(&p)) {
            by_dir.entry(dir.path.clone()).or_default().push(id);
        }
    }
    let mut out = Vec::new();
    for (dir, files) in by_dir {
        let base = pathenc::encode(&dir);
        let mut proposed: Vec<ProposedStatement> = Vec::new();
        let mut evidence = Vec::new();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        let names: Vec<&[u8]> = files.iter().map(|f| pathenc::file_name(&ctx.current[f].path)).collect();
        let verified: Vec<bool> = files
            .iter()
            .map(|f| {
                let c = &ctx.current[f];
                file_status(&c.content, c.modified_any) == "verified" && c.issue.is_none() && c.blob.is_some()
            })
            .collect();
        // A verified file whose content is a manifest is a sidecar, never
        // the file a sidecar describes.
        let is_manifest = |f: usize| verified[f] && ctx.current[&files[f]].blob.is_some_and(|b| manifests.contains_key(&b));
        let mut index = Names::new(&names);
        for (mi, m) in files.iter().enumerate() {
            let mc = &ctx.current[m];
            if !verified[mi] {
                continue;
            }
            let Some(of_m) = mc.blob.and_then(|b| manifests.get(&b)) else { continue };
            if !of_m.iter().any(|x| x.2 == 1) {
                continue;
            }
            let m_name = names[mi];
            let Some(stem) = without_extension(m_name) else { continue };
            let described: Vec<usize> = index
                .described(stem)
                .into_iter()
                .filter(|&f| f != mi && !is_manifest(f))
                .collect();
            // Exactly one file matches, and it is verified.
            let [f] = described.as_slice() else { continue };
            if !verified[*f] {
                continue;
            }
            let fc = &ctx.current[&files[*f]];
            let f_blob = fc.blob.expect("a verified file has a Blob");
            // Verified by status is not always what a statement accepts: a
            // later listing that could not read the file's metadata leaves
            // it verified, and a path line naming it unresolved.
            if !links::resolves(conn, epoch, &fc.path)? {
                continue;
            }
            let path = pathenc::encode(pathenc::file_name(&fc.path));
            for (row, public, records, label) in of_m {
                if *records != 1 || linked.contains(&(*row, f_blob)) || !seen.insert((public.clone(), path.clone())) {
                    continue;
                }
                let sidecar = pathenc::encode(m_name);
                evidence.push(Evidence {
                    path: pathenc::encode(&fc.path),
                    detail: format!("described by {sidecar} beside it, a manifest of one record ({label}), {public}"),
                });
                proposed.push(ProposedStatement {
                    manifest: public.clone(),
                    base: base.clone(),
                    sidecar,
                    path: path.clone(),
                    blob: ctx.blob(Some(f_blob)),
                });
            }
        }
        if proposed.is_empty() {
            continue;
        }
        let at = if base.is_empty() { "the root directory".to_string() } else { format!("/{base}") };
        out.push(make(
            "sidecar-links",
            priority::SIDECAR_LINKS,
            format!(
                "Link {} in {at} to the {} {} describe{}",
                plural(proposed.len(), "sidecar", "sidecars"),
                if proposed.len() == 1 { "file" } else { "files" },
                if proposed.len() == 1 { "it" } else { "they" },
                if proposed.len() == 1 { "s" } else { "" },
            ),
            &format!(
                "In {at}, each of these verified files is a manifest of one record whose name extends the name of exactly one other verified file there, as x.json, x.info.json, and x.mp4.json each extend x.mp4, and no current statement about the manifest links that file."
            ),
            "A name is a convention, not proof: a sidecar may describe something else. Each statement links the file to the manifest as a whole; it can be withdrawn, and stays in history.",
            "Records which file each sidecar describes, so that the file's views show its manifest and the record.",
            Action::LinkStatements { statements: proposed },
            evidence,
            ctx.seq,
        ));
    }
    out.truncate(100);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_keys() {
        let a = sequence_key("5-Level Paging and 5-Level EPT - Intel - Revision 1.0 (December, 2016).pdf");
        let b = sequence_key("5-Level Paging and 5-Level EPT - Intel - Revision 1.1 (May, 2017).pdf");
        assert_eq!(a, b);
        assert!(a.is_some());
        assert_eq!(
            sequence_key("Proof of Concept or GTFO - v13 (October 18th, 2016).pdf"),
            sequence_key("Proof of Concept or GTFO - v17 (30th December, 2017).pdf")
        );
        assert_ne!(sequence_key("report.pdf"), sequence_key("summary.pdf"));
        assert_eq!(sequence_key("12.pdf"), None);
        assert_eq!(sequence_key("IMG_1234.JPG"), None);
        assert_eq!(sequence_key("file042.txt"), None);
    }

    #[test]
    fn a_sidecar_describes_the_file_whose_name_its_name_extends() {
        let d = |m: &str, f: &str| describes(without_extension(m.as_bytes()).unwrap(), f.as_bytes());
        assert!(d("x.json", "x.mp4"));
        assert!(d("x.info.json", "x.mp4"));
        assert!(d("x.mp4.json", "x.mp4"));
        assert!(d("x.json", "x"));
        assert!(d("a.b.c.json", "a.b.mkv"));
        assert!(!d("x.json", "xy.mp4"));
        assert!(!d("xy.json", "x.mp4"));
        assert!(!d("x.json", "X.mp4"), "bytes, case and all");
        assert!(!d("x.json", "x.info.json"));
        assert!(!d("x.info.json", "x.mp4.json"));
        assert!(!d("x.json", ".mp4"));
        assert_eq!(without_extension(b"README"), None);
        assert_eq!(without_extension(b".json"), None, "a leading dot starts no extension");
    }

    #[test]
    fn lookup_finds_what_the_rule_describes() {
        let names: Vec<&[u8]> = [
            "x.mp4", "x", "x.json", "x.info.json", "x.mp4.json", "xy.mp4", "X.mp4", "a.b.mkv", "a.b.c.json", "a", "a.b", ".x", ".x.json", "x.",
            "x..json", "y.json.mp4", "y.json", "notes", "notes.json",
        ]
        .iter()
        .map(|n| n.as_bytes())
        .collect();
        let mut index = Names::new(&names);
        for m in &names {
            let Some(stem) = without_extension(m) else { continue };
            let by_rule: Vec<usize> = (0..names.len()).filter(|&f| describes(stem, names[f])).collect();
            assert_eq!(index.described(stem), by_rule, "{}", String::from_utf8_lossy(m));
        }
    }

    #[test]
    fn a_directory_of_ten_thousand_pairs_costs_lookups_not_comparisons() {
        let n = 10_000;
        let owned: Vec<String> = (0..n).flat_map(|i| [format!("v{i:05}.mp4"), format!("v{i:05}.json")]).collect();
        let names: Vec<&[u8]> = owned.iter().map(|n| n.as_bytes()).collect();
        let mut index = Names::new(&names);
        for i in 0..n {
            let stem = without_extension(names[2 * i + 1]).unwrap();
            let found: Vec<usize> = index.described(stem).into_iter().filter(|&f| f != 2 * i + 1).collect();
            assert_eq!(found, [2 * i]);
        }
        // Two lookups per sidecar, where testing every file would make
        // 2 * n of them per sidecar.
        assert!(index.lookups <= 2 * n, "{} lookups", index.lookups);
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["v10", "v9", "v1.10", "v1.2"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["v1.2", "v1.10", "v9", "v10"]);
    }
}
