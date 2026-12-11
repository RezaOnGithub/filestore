// Shapes returned by the Filestore HTTP API (see crates/filestore/src/query.rs,
// advise.rs, semantic.rs). Paths are root-relative; "" is the root.

export type Operation = "inventory" | "verify" | "check";

export type FileStatus = "verified" | "modified" | "plausible" | "changed" | "unidentified";
export type DirStatus = "listed" | "stale" | "unlisted" | "boundary";
export type Status = FileStatus | DirStatus | "symlink" | "other" | "unknown" | "gone" | "previous_epoch" | "formerly_verified";

/** An extractor a Verify request names besides the default ones; `config` holds its settings. */
export interface ExtractorRequest {
  name: string;
  config?: Record<string, unknown>;
}

/**
 * A rendering that makes a file target a manifest: a built-in extractor by
 * name, or a registered converter by name and version, with its settings.
 */
export type ManifestRequest =
  | { extractor: "json" | "jsonl"; config?: Record<string, never> }
  | { converter: string; version: string; config?: Record<string, unknown> };

export interface Target {
  path: string;
  kind: "dir" | "file";
  depth?: number | null;
  compare_blob?: string | null;
  /** File targets of a verify only; omitted in responses when empty. */
  manifests?: ManifestRequest[];
}

export interface Progress {
  scan_id: number;
  operation: Operation | null;
  started_at: number;
  dirs_listed: number;
  entries_seen: number;
  files_read: number;
  bytes_read: number;
  problems: number;
  current: string;
}

export interface EpochView {
  id: string;
  number: number;
  fs_context: string;
  root_ino: number;
  reason: string;
  created_at: number;
}

export interface CatalogInfo {
  catalog: string;
  root: string;
  archive_id: string;
  epoch: EpochView | null;
  epochs: number;
  publication_seq: number;
  pending_root_change: null | {
    reason: string;
    message: string;
    fs_context: string;
    root_ino: number;
    previous_fs_context: string;
    previous_root_ino: number;
    detected_at: number;
    scan_id: number;
  };
  verify_horizon_days: number;
  scans: number;
  blobs: number;
  semantic_ops: number;
}

export interface RunOutcome {
  scan_id: number;
  outcome: string;
  publication_seq: number | null;
  error: string | null;
  summary: ScanSummary;
}

export interface ServerStatus {
  busy: Progress | null;
  queued: number[];
  data_version: number;
  info: CatalogInfo | null;
  last_scan: RunOutcome | null;
  recovered: number;
}

export interface Assignment {
  hierarchy: string;
  hierarchy_name: string;
  tag: string;
  tag_path: string;
}

export interface Counts {
  files: number;
  bytes: number;
  verified: number;
  modified: number;
  plausible: number;
  changed: number;
  unidentified: number;
  issues: number;
  overdue: number;
  dirs: number;
  dirs_unlisted: number;
  dirs_stale: number;
  dirs_issue: number;
  boundaries: number;
  other: number;
}

export interface Issue {
  code: string;
  detail: string | null;
  at: number | null;
}

/** The thumbnail a view shows: artifact `name` of `blob`, which is another Blob when it comes from a thumbnail override. */
export interface Thumbnail {
  blob: string;
  name: string;
  override: boolean;
}

export interface Listing {
  listed_at: number | null;
  scan_seq: number | null;
  entries: number | null;
  stale: boolean;
  issue: Issue | null;
}

export interface Entry {
  path: string;
  name: string;
  kind: "file" | "dir" | "symlink" | "other" | null;
  status: Status;
  present: boolean;
  epoch: number;
  ino: number | null;
  size: number | null;
  mtime_ms: number | null;
  first_seen_at: number;
  last_seen_at: number;
  last_seen_seq: number;
  ended_at: number | null;
  end_reason: string | null;
  boundary: boolean;
  meta_issue: string | null;
  blob: string | null;
  blob_size: number | null;
  content_at: number | null;
  modified: "size" | "mtime" | "ctime" | null;
  verified_blob: string | null;
  verified_at: number | null;
  overdue: boolean;
  check: { result: string; at: number; blob: string | null } | null;
  prev_blob: string | null;
  issue: Issue | null;
  listing: Listing | null;
  format: string | null;
  /** The thumbnail shown for `blob`, at /api/blobs/{thumbnail.blob}/artifacts/{thumbnail.name}. */
  thumbnail: Thumbnail | null;
  tags: Assignment[];
  lineages: number;
  subtree: Counts | null;
}

export interface DirView {
  path: string;
  crumbs: { name: string; path: string }[];
  dir: Entry | null;
  previous: Entry | null;
  entries: Entry[];
  history: Entry[];
  truncated: boolean;
}

export interface TreeNode {
  name: string;
  path: string;
  status: Status;
  has_subdirs: boolean;
  counts: Counts;
  listing: Listing | null;
}

export interface EventView {
  at: number;
  order: number;
  scan: number;
  operation: Operation;
  published: boolean;
  outcome: string | null;
  kind: "observation" | "listing" | "read";
  summary: string;
  ok: boolean | null;
}

export interface RevisionRef {
  revision: string;
  label: string | null;
  lineage: string;
  lineage_title: string;
}

export interface LocationDetail {
  path: string;
  current: Entry | null;
  occurrences: Entry[];
  events: EventView[];
  same_inode: { path: string; status: string; present: boolean; ended_at: number | null }[];
  revisions: RevisionRef[];
  /** Links of the current Blob; empty unless the file is verified, modified, or plausible. */
  links: LocatedLink[];
  /** Manifests of the current Blob, under the same condition as `links`. */
  manifests: Manifest[];
}

export interface BlobRow {
  id: string;
  size: number;
  created_at: number;
  format: string | null;
  present: number;
  paths: string[];
  tags: Assignment[];
  lineages: number;
}

export interface BlobDetail {
  id: string;
  size: number;
  created_at: number;
  admitted_scan: number;
  admitted_path: string;
  /** The thumbnail shown for this Blob, at /api/blobs/{thumbnail.blob}/artifacts/{thumbnail.name}. */
  thumbnail: Thumbnail | null;
  /** The Blob whose thumbnail this one's override names, whether or not that has one now. */
  thumbnail_override: string | null;
  metadata: { extractor: string; version: string; config: string; payload: Record<string, unknown>; scan: number; created_at: number }[];
  baselines: string[];
  occurrences: {
    path: string;
    status: string;
    present: boolean;
    verified_at: number | null;
    content_at: number | null;
    ended_at: number | null;
    end_reason: string | null;
  }[];
  recognitions: number;
  tags: Assignment[];
  revisions: RevisionRef[];
  /** Every current link of the Blob, by statement and line. */
  links: Link[];
  /** The Blob's manifests, oldest first. */
  manifests: Manifest[];
}

/** A closed scan's summary; a fatal failure has only `fatal`. */
export interface ScanSummary {
  counts?: Record<string, number>;
  gaps?: number;
  gaps_by_code?: Record<string, number>;
  targets?: { path: string; kind: string; depth?: number; status: string; reason?: string }[];
  cancelled?: boolean;
  fatal?: string;
}

export interface ScanView {
  id: number;
  public_id: string;
  operation: Operation;
  targets: Target[];
  /** Extractors the request named besides the default ones; `config` is canonical JSON text. */
  extractors: { name: string; config: string }[];
  state: "queued" | "running" | "closed";
  outcome: string | null;
  requested_at: number;
  started_at: number | null;
  finished_at: number | null;
  publication_seq: number | null;
  summary: ScanSummary | null;
  policy: Record<string, unknown> | null;
  error: string | null;
  scanner_version: string | null;
  advisor: string | null;
  suggestion: string | null;
  /** The bundle (`stmt_…`) the request checks at its one target. */
  bundle: string | null;
}

export interface ScanDetail {
  scan: ScanView;
  diagnostics: { at: number; severity: string; code: string; message: string; path: string | null }[];
  diagnostics_total: number;
  proposal: Suggestion | null;
  /** For a published scan that named a bundle: its check, without the report. */
  bundle_check: BundleCheck | null;
  /** The manifests its reads made, oldest first (at most 1,000). */
  manifests: Manifest[];
  manifests_total: number;
}

export interface ProposedRevision {
  blob: string;
  label: string | null;
  path: string;
}

/** A link statement a suggestion proposes: manifest `manifest`, base `base`, one line `{path}`; `sidecar` holds the manifest. */
export interface ProposedStatement {
  manifest: string;
  base: string;
  sidecar: string;
  path: string;
  blob: string;
}

export type Action =
  | { type: "scan"; operation: Operation; targets: Target[]; extractors: ExtractorRequest[]; bundle: string | null }
  | { type: "link_statements"; statements: ProposedStatement[] }
  | { type: "create_lineage"; title: string; revisions: ProposedRevision[] }
  | {
      type: "add_revision";
      lineage: string;
      lineage_title: string;
      parent: string;
      parent_label: string | null;
      revision: ProposedRevision;
    };

export interface Suggestion {
  id: string;
  advisor: string;
  advisor_version: number;
  priority: number;
  title: string;
  reason: string;
  uncertainty: string;
  resolves: string;
  action: Action;
  evidence: { path: string; detail: string }[];
  evidence_total: number;
  input_seq: number;
}

export interface TagView {
  id: string;
  name: string;
  parent: string | null;
  path: string;
  usage: number;
}

export interface Hierarchy {
  id: string;
  name: string;
  tags: TagView[];
}

export interface TagTargets {
  tag: TagView;
  blobs: { id: string; size: number; tag_path: string; paths: string[] }[];
  lineages: { id: string; label: string; tag_path: string }[];
  revisions: { id: string; label: string; tag_path: string; lineage: string | null }[];
}

export interface LineageSummary {
  id: string;
  title: string;
  created_at: number;
  revisions: number;
  tags: Assignment[];
}

export interface RevisionView {
  id: string;
  label: string | null;
  blob: string;
  blob_size: number;
  format: string | null;
  created_at: number;
  removed: boolean;
  parents: string[];
  tags: Assignment[];
  paths: string[];
}

export interface LineageView {
  id: string;
  title: string;
  created_at: number;
  removed: boolean;
  tags: Assignment[];
  revisions: RevisionView[];
}

export interface OpView {
  id: string;
  kind: string;
  actor: string;
  summary: string;
  changes: unknown;
  created_at: number;
  advisor: string | null;
}

// ----- link statements and bundles (doc/API.md, "Link statements") -----

/** The program that produced a statement, or the frontend that submitted it. */
export interface Submitter {
  name: string;
  version: string;
  configuration: string;
}

export type BundleState = "intact" | "plausibly_intact" | "damaged" | "unresolved";

export interface BundleCounts {
  expected: number;
  verified_match: number;
  sample_match: number;
  changed: number;
  missing: number;
  unresolved: number;
  added: number;
}

/** A bundle's state at a base directory, as one scan found it. */
export interface BundleCheck {
  scan: number;
  operation: "check" | "verify";
  base: string;
  publication_seq: number;
  checked_at: number | null;
  state: BundleState;
  counts: BundleCounts;
  /** A later publication changed what the catalog holds about one of the bundle's paths under `base`. */
  newer_evidence: boolean;
  /** A user dismissed this check: the bundle is not shown at `base` while it is the latest there. */
  dismissed: boolean;
}

export interface Statement {
  id: string;
  bundle: boolean;
  manifest: string | null;
  submitter: Submitter;
  base: string | null;
  observed_since: number | null;
  evaluated_seq: number | null;
  replaces: string | null;
  replaced_by: string | null;
  status: "current" | "superseded" | "withdrawn";
  created_at: number;
  withdrawn_at: number | null;
  links: number;
  op: string;
  /** The latest check at each base where it was checked, by base. */
  checks: BundleCheck[];
}

export interface StatementLine {
  ordinal: number;
  blob: string;
  path: string | null;
  role: string | null;
  record: number | null;
  entry: string | null;
  /** The JSON value the line names: its entry, or its record; null when omitted (`value_omitted`): larger than 4 KiB, or beyond what one response inlines (the first 1,000 links and 256 KiB). */
  value: unknown;
  value_omitted: boolean;
  verified_in_scan: number | null;
  observed_in_scan: number | null;
  /** Current files at this path under the bundle's bases that hold `blob`. */
  files: string[];
}

export interface StatementDetail extends Statement {
  lines: StatementLine[];
}

export type ReportOutcome = "verified_match" | "sample_match" | "changed" | "missing" | "unresolved";

export interface BundleReport {
  counts: BundleCounts;
  paths: { path: string; expected: string; outcome: ReportOutcome; found: string | null; kind: string | null; reason: string | null }[];
  added: string[];
  structure: { path: string; kind: string | null; expected: "dir" | null }[];
  unlisted: string[];
}

export interface BundleCheckDetail extends BundleCheck {
  statement: string;
  report: BundleReport;
}

/** A current link of a Blob. */
export interface Link {
  statement: string;
  bundle: boolean;
  manifest: string | null;
  submitter: Submitter;
  base: string | null;
  ordinal: number;
  path: string | null;
  role: string | null;
  record: number | null;
  entry: string | null;
  /** The JSON value the link names: its entry, or its record; null when omitted (`value_omitted`): larger than 4 KiB, or beyond what one response inlines (the first 1,000 links and 256 KiB). */
  value: unknown;
  value_omitted: boolean;
}

/** A link as a file's view shows it: whether its bundle occurs at the file's location. */
export interface LocatedLink extends Link {
  applies: boolean;
  bundle_base: string | null;
  /** The bundle's latest check at `bundle_base`; null when it applies on the declaration alone. */
  check: BundleCheck | null;
}

/** A line of a rejected statement. */
export interface StatementFailure {
  line: number;
  reason: string;
  path: string | null;
  message: string;
}

/** The current files below a directory, and whether a statement could name each by path. */
export interface FilesBelow {
  path: string;
  files: { path: string; reason: string | null; message: string | null }[];
  total: number;
  unresolved: number;
  truncated: boolean;
  others: number;
  /** `issue`: why the directory's last listing attempt failed, if one did. */
  incomplete: { path: string; status: "unlisted" | "stale" | "boundary"; issue: string | null }[];
  incomplete_total: number;
}

/** A Blob rendered as JSON records (doc/API.md, "Manifests"). */
export interface Manifest {
  id: string;
  blob: string;
  /** Which namespace `name` is in: a built-in extractor or a converter. */
  kind: "builtin" | "converter";
  name: string;
  version: string;
  /** Canonical JSON text. */
  config: string;
  /** The converter that rendered it: /api/converters/{name}/{version} has its script. */
  converter: { name: string; version: string } | null;
  records: number;
  scan: number;
  created_at: number;
  /** Current paths where its Blob is verified or plausible. */
  paths: string[];
}

/** A current link to a manifest's record, or to the manifest as a whole, with the files that hold its Blob. */
export interface RecordLink {
  statement: string;
  bundle: boolean;
  /** Its line among the statement's links, from 0. */
  ordinal: number;
  blob: string;
  /** In a bundle, the file's path in the bundle. */
  path: string | null;
  entry: string | null;
  role: string | null;
  /** Current paths where the Blob is verified or plausible. */
  paths: string[];
}

/** One record, as stored, with the first 100 current links that name it. */
export interface RecordView {
  ordinal: number;
  data: unknown;
  links: RecordLink[];
  links_total: number;
}

/** A page of the manifests that match a query, newest first (`GET /api/manifests`). */
export interface ManifestPage {
  manifests: Manifest[];
  /** Manifests that match, on this page or not. */
  total: number;
  offset: number;
  limit: number;
}

/** A page of a manifest's records (`GET /api/manifests/{id}/records`). */
export interface RecordsPage {
  manifest: string;
  /** Records that pass the filters. */
  total: number;
  offset: number;
  limit: number;
  /** Without `select`. */
  records: RecordView[];
  /** With `select`: the element at that path of each record. */
  values: { ordinal: number; found: boolean; value: unknown }[];
  /** Links to the manifest as a whole, the same on every page. */
  links_to_manifest: RecordLink[];
  links_to_manifest_total: number;
}

/** A query for a page of records: filters, paging, and an optional `select`. */
export interface RecordQuery {
  offset?: number;
  limit?: number;
  path?: string;
  equals?: string;
  contains?: string;
  select?: string;
  /** `false`: the records without their data, their links only. */
  data?: boolean;
}

/** A registered converter, as listed. */
export interface Converter {
  name: string;
  version: string;
  created_at: number;
  op: string;
  /** Size of its script. */
  bytes: number;
  manifests: number;
}

export interface ConverterDetail extends Converter {
  script: string;
}
