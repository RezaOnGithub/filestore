# Filestore prototype: implementation notes

This document records how the prototype in `crates/` and `web/` relates to
[DESIGN.md](DESIGN.md). It covers where the implementation deviates from the
proposal, how it handles situations the proposal does not address, and the
other design decisions made along the way. For each one it also describes
the effect on use cases and day-to-day operation.

Terms follow DESIGN.md (Blob, Location, Observation, Occurrence, Inventory,
Verify, Check), and "§" always refers to a section of DESIGN.md. Sections of
this document are referred to by number alone ("see 1.2"). Code references
are relative to `crates/filestore/src/` unless stated otherwise. The implemented schema is drawn in
[SCHEMA.dot](SCHEMA.dot), which is generated from `schema.sql` by
[schema_dot.py](schema_dot.py).

Each deviation is labeled:

| Label | Meaning |
| --- | --- |
| **Equivalent** | Same guarantee, different mechanism. |
| **Simplified** | A narrower or weaker guarantee; the limitation and what eventually reveals it are described. |
| **Omitted** | Not implemented. |
| **Extension** | Behavior the proposal does not specify. |

## Contents

1. [Deviations from the proposal](#1-deviations-from-the-proposal)
2. [Situations the proposal does not cover](#2-situations-the-proposal-does-not-cover)
3. [Other design decisions](#3-other-design-decisions)
4. [Defaults and limits](#4-defaults-and-limits)
5. [Measured performance](#5-measured-performance)

---

## 1. Deviations from the proposal

### 1.1 Sampling policy (§6.3) — Simplified

**Proposal.** Check reads a byte budget anchored at 80% of a 1 MiB file and
growing logarithmically above it, in 16 KiB blocks. Interior blocks are
chosen by Floyd's algorithm from a BLAKE3 key-derivation stream with
rejection sampling. Files below the anchor are sampled as well, and need a
baseline.

**Prototype** (`sample.rs`). The policy `filestore-sample/1;block=65536;count=16`
works as follows:

* With `N = ceil(size / 64 KiB)`: if `N ≤ 16` (files up to 1 MiB), the plan
  covers the whole file and Check performs the full Verify procedure.
* Otherwise exactly 16 blocks are read, at indices `j·(N−1)/15` for
  `j = 0..15`. These are evenly spaced and always include the first and last
  block.
* The token keeps the proposal's framing:
  `BLAKE3::derive_key("filestore sample token v1", …)` over the policy
  encoding, the size, the block count, and each block's offset, length, and
  bytes. Streamed (Verify) and block-wise (Check) computation give the same
  token, which `sample.rs` tests.
* Baselines are stored only for sampled-plan sizes (> 1 MiB). Smaller files
  need none because Check reads them fully.

**Why.** The proposal's algorithm costs a lot of specification and test
vectors (Floyd selection, rejection sampling, logarithmic bands) for little
practical benefit in a non-adversarial archive. Both schemes have fixed,
public positions and the same blind spot. A fixed count bounds the cost of a
sampled Check at 1 MiB of reads and 16 seeks per file, at any file size.
That matters on spinning disks, where the proposal's 132 seeks for a 1 GiB
file dominate the read time.

**Impact.**

| File size | Proposal reads | Prototype reads |
| --- | --- | --- |
| ≤ 1 MiB | ~80% sampled; baseline required | 100% (a Verify; no baseline) |
| 4 MiB | 68 blocks, 1.06 MiB | 16 blocks, 1 MiB |
| 1 GiB | 132 blocks, 2.06 MiB | 16 blocks, 1 MiB |
| 1 TiB | 212 blocks, 3.31 MiB | 16 blocks, 1 MiB |

* Small files are always exactly verified by Check. Archives with many small
  files therefore get stronger evidence at a small extra cost: at most 20%
  more bytes for those files.
* Large files get thinner coverage than in the proposal. An edit confined to
  unsampled bytes keeps the size and escapes Check (*plausible*) in both
  designs; it is somewhat likelier here for multi-GiB files.
  `check_matches_samples_and_misses_unsampled_edits` in `tests/scan.rs`
  pins this blind spot down.
* Evenly spaced positions can miss periodic edits with exactly the stride
  period. Random positions have no such pattern, but they offered no
  practical advantage for a non-adversarial archive.
* The policy is versioned by its encoding. A different block size or count
  produces new, incompatible baselines, and Check then reports `no_baseline`
  until a Verify. There is no setting to change it yet.

### 1.2 Location checks compare only the final object (§3.4 step 5) — Simplified

**Proposal.** After reading, re-resolve the location under the root and
check that *its components and final entry* still denote the observed
objects.

**Prototype** (`Run::location_check`, `fsx::locate`). The full path is
re-resolved from the open root handle with a single `openat2(O_PATH)` using
`RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV`, and only the
final object's device and inode are compared with the opened handle.
Intermediate directories are not compared with the anchors or listings that
led to the file. The same applies to the location check after a directory
listing.

The projection compounds this. `Projector::apply_obs` attaches an
observation to whichever directory occurrence is current at the parent
*location*. It does not use the observation's recorded `parent_obs_id`.

**Consequence.** Take a directory `d` that is listed by a scan, then
replaced by a new directory before the scan opens `d/f`, with the same file
object moved into the replacement:

1. The read succeeds, the location check confirms (same inode at
   `d/f`), and the file is recorded as *verified* under the old instance
   of `d`, the one this scan listed.
2. Any later scan that observes `d` sees a different inode and ends the
   old instance together with its descendants (`ancestor_ended`). That
   includes an Inventory of its parent, any listing of `d`, and a file
   target below `d`, whose ancestors are re-anchored at the start of
   every scan.
3. `d/f` then becomes a new, *unidentified* occurrence. Its previous
   content is remembered as the path's last verified Blob, so Check
   compares against it (*plausible*, or *verified* for files up to
   1 MiB) and Verify re-establishes it.

If the replacement holds a different object at `d/f`, step 1 instead starts
a new occurrence: its inode differs from the listing entry. It still sits
under the old directory instance, and steps 2–3 correct it the same way.
`tests/limitations.rs` reproduces the scenario with a real directory swap.

**Impact.**

* The content evidence is always about the right object: the one actually
  opened at that path and read stably. Only the *directory-instance* lineage
  is wrong, and only for the interval between the swap and the next
  observation of the parent.
* No absence claim is affected. Absence comes only from complete, stable,
  location-confirmed listings, and those do check the listed directory
  itself.
* An ABA sequence (swap, read, swap back before the next scan) is
  undetectable. Per-component checks would not catch it either if the
  intermediate state happened between two checks.
* To make this compliant: walk the path component by component with
  `openat(O_PATH | O_NOFOLLOW)` and compare each directory's inode with the
  anchor chain (or the listing's `dir_obs`). Then make the projection attach
  through `parent_obs_id` instead of the parent location's current
  occurrence. Both changes are local to `scan.rs` and `project.rs`.

### 1.3 Root bindings, activation, and restore comparison (§3.3) — Simplified / Omitted

**Proposal.** Root bindings (candidate or active), an append-only
activation chain, candidate scans published under their own binding, and a
frozen reference view with an exception report (changed, missing,
unresolved, and added counts; 1% and 20-exception thresholds) reviewed
before adoption. There is also an explicit "restore" action for in-place
restores that keep the root's identity.

**Prototype.**

* **One implicit binding.** The root path is stored relative to the catalog
  (§3.1), and `epochs` records the filesystem context and root inode. The
  active epoch is the latest row.
* **Identity check.** Every scan compares the root against the active epoch
  when it starts and again before publishing. A mismatch fails the scan,
  publishes nothing, and stores `pending_root_change` in `meta`. The UI shows
  a banner, and scans stay blocked until the user adopts the change.
* **Adoption.** `scan::adopt_root_identity` appends a new epoch, recorded as
  an `adopt_root_identity` semantic operation. If the root returns to its
  old identity, the pending change clears on the next scan, or when an
  adoption is requested: it finds nothing to adopt, answers 409, and
  clears the stale pending change.
* **Omitted:** candidate bindings, the reference view, the exception
  report, thresholds, and the explicit restore action.

**Impact by scenario.**

| Scenario | What happens |
| --- | --- |
| Reboot, remount, disk moved to another machine (same filesystem) | Same context and root inode: the epoch continues; listings and verification ages keep their meaning. |
| Archive copied or restored onto a different filesystem, or root directory recreated | Scans fail with *root replaced* or *filesystem context changed* until adoption. After adoption every location starts unidentified in the new epoch; Check compares each path with the last content verified there in any epoch (plausible for large files, verified for files ≤ 1 MiB), and Verify recovers Blob IDs with their tags and revisions. |
| In-place restore that keeps the root inode (e.g. `rsync` into the existing tree) | Indistinguishable from ordinary edits. Files rewritten with new inodes become new occurrences (Check compares with the path's previous Blob); files rewritten in place show *modified?*. Nothing is wrongly reported as verified, but there is no single "restore" report. |
| Wrong disk mounted at the root path | Detected as a context change; nothing is published; the user must not adopt it. The adoption dialog shows both identities but offers no content comparison to help decide. |

Without the comparison report, deciding to adopt relies on the user's
judgement. The workaround is to adopt, run Check, and review the results.
After adoption, though, nothing distinguishes "restored correctly" from
"different archive" except those Check results. The report is to reuse
the expected-tree report built for bundles (`report.rs`, 1.17), because
both compare a tree with an expected path→Blob mapping; its exception
budget and thresholds are not built yet ([PLANS.md](PLANS.md), section 4).

### 1.4 Filesystem comparison context (§3.3, Q10) — Equivalent, with a caveat

**Prototype** (`fsx::fs_context`, `fsx::same_context`). The context string
always contains the filesystem type and the `statfs` filesystem ID. It adds
`uuid=` when `FS_IOC_GETFSUUID` works (Linux 6.7+, filesystem-dependent) and
`subvol=` when `STATX_SUBVOL` does (Linux 6.10+). Contexts are compared
structurally:

1. The filesystem types must match.
2. When both sides have a UUID, it decides; otherwise the statfs IDs must
   match.
3. When both sides know the subvolume, it must match.
4. Parts present on only one side are ignored, so kernel upgrades and
   downgrades do not look like a different filesystem.

**Caveat.** XFS derives its statfs ID from the device number. On kernels
without `FS_IOC_GETFSUUID`, renumbering a device between boots (for
example, a USB disk enumerated in a different order) looks like a
different filesystem and blocks scans until adoption, which costs listing
coverage and verification ages. ext4 and btrfs derive the ID from the
filesystem UUID and are unaffected.

### 1.5 Scan requests, sessions, and targets (§5.1, §13.1, Q15) — Simplified

* **Request and session are one row.** A `scans` row is both the durable
  request and its single session, matching Q15's proposed direction: one
  session per request; a failed or abandoned scan finishes its request; a
  re-run is a new request.
* **Queued requests survive restarts.** The server re-enqueues them at
  startup. A queued request can be cancelled; it then closes with the extra
  outcome `cancelled` (Q15).
* **One request-level option.** A Verify request may name extractors to
  run besides the default ones (`scans.extractors`; see 1.10). The sampling
  policy and retry limit are fixed. The session records what was used,
  extractors included, in `scans.policy`.
* **A comparison Blob per file target** (§13.1's `comparison_blob_id`).
  A file target of a Check or Verify may name a Blob,
  `Target::compare_blob`, kept in `scans.targets`; see 1.9 for what the
  scanner does with it. Normalization keeps such a target even under a
  directory target that covers it, because the scanner looks the Blob up
  by path wherever it reaches the file; a plain target for the same file
  merges into it, and two different Blobs for one file are refused. An
  Inventory cannot name one.
* **Target normalization** (`scan::normalize_targets`) removes duplicates
  and targets covered by a directory target of sufficient depth. A file
  target at the *same* path as a directory target is kept.
* **Target results** live in `scans.summary.targets` (path, status
  `done | finished_with_gaps | failed | not_started`, reason) rather than in
  a separate table.

### 1.6 Attempt recording and durability (§9.1–9.2) — Equivalent for published evidence

* **Listings are written as one unit.** A listing is buffered in memory
  (names plus one `statx` per entry) and written as attempt, opened
  observation, entries, and result in a single transaction. Inserting
  the result closes the attempt (an `observations` trigger rejects later
  entries), so closure is still enforced. If the process crashes
  mid-listing, the listing leaves no row at all rather than an unfinished
  attempt.
* **Reads insert the attempt and the opened observation before hashing.**
  The result, Blob admission, baseline, and extractor outputs are written in
  one savepoint afterwards, as the proposal requires.
* **Batching.** Consecutive attempts share one write transaction for up to
  250 ms (`BATCH_INTERVAL`). Each attempt's own atomic section nests inside
  it as a savepoint. Before hashing a file of 8 MiB or more (`LARGE_READ`),
  and before a seeking extractor runs (1.10), the batch is committed, so no
  transaction stays open during long reads or while an external program
  runs.

  The reason: one commit per attempt cost about 33 WAL page writes per file
  and capped Verify at about 1,200 small files per second. Batching more
  than doubled throughput (section 5).

  The cost: a crash loses up to 250 ms of *unpublished* attempts. Abandoned
  scans are never resumed or published, so no published evidence is lost;
  the diagnostics of the abandoned scan are just slightly less complete.
* **No selection tables.** `selected_directory_results` and
  `selected_file_results` are not needed. Publication makes every terminal
  attempt of the scan an input to the projection, which is what the
  proposal's selection rows had to express anyway: "include all terminal
  attempts, including failures".

### 1.7 Closure and immutability (§9.4) — Equivalent

Triggers in `schema.sql`:

* Evidence rows (observations, enumerations and their results, reads and
  their results, diagnostics, derived metadata, extractor failures,
  manifests and their records) can be inserted only while their scan is
  `running`. A manifest's records have ordinals below its count, so a
  manifest has exactly its counted records (1.18).
* Entries cannot be added to an enumeration that has a result.
* A closed scan row cannot be updated.
* Evidence tables, `blobs`, `baselines`, `locations`, `epochs`,
  `sampling_policies`, and `converters` reject `UPDATE` and `DELETE`.
* `revisions.blob_id` and `revisions.lineage_id` are immutable.
* Link statements (1.17) reject `DELETE` and every `UPDATE` but setting
  `withdrawn_at` once, on a statement no other one replaces; a statement
  cannot replace a withdrawn one, and `replaces_statement_id` is unique.
  Their links reject `UPDATE` and `DELETE`, and an insert that does not
  fit its statement (a bundle's link has a path, other links none; no
  record or entry without a manifest).
* Finalization checks that it closed exactly one running scan before
  applying the projection.

**Code-enforced, not schema-enforced:**

* A Blob's `admitted_from_read_id` is an accepted full recognition (the
  result row is inserted after the Blob in the same savepoint).
* At most one publication per scan and the uniqueness of
  `publication_seq` (a UNIQUE column).
* A statement's links are inserted only in the atomic section that
  inserts the statement.

### 1.8 The projection (§7, §13.7) — Simplified

* **One materialized table.** `occurrences` holds one row per occurrence.
  Rows for files and directories are the occurrences and directory instances
  of the proposal. It is updated in the publication transaction and can be
  rebuilt from published evidence (`project::rebuild`, `filestore rebuild`).
  `project::snapshot` exists so tests can assert that rebuilt and
  incremental projections are identical.
* **Bundle checks** (1.17) are a second rebuildable table, `bundle_checks`,
  written by `project::apply_scan` for a scan that named a bundle and
  recomputed by `project::rebuild`; the snapshot includes them.
  Manifests (1.18) are not projection but evidence, like derived
  metadata: `project::rebuild` leaves them alone.
* **Only the latest publication is materialized.** There are no as-of views
  ("the tree as of publication #12") and no cache keyed by interpretation
  version. `INTERPRETATION_VERSION` is declared but not yet used. Changing a
  projection rule requires `filestore rebuild` on existing catalogs.
* **Continuity.** The same epoch, kind, and inode, under the current parent
  occurrence (see 1.2), means the same occurrence. Inode generation
  numbers are not recorded: reading them needs an ioctl per file, and
  btrfs, the development filesystem, does not reuse inode numbers in
  practice. On ext4 an inode reused within one epoch can therefore look like
  continuity. The next usual content check then shows a size or sample
  mismatch rather than silently accepting different content. What was
  ruled out at the old file (1.9) carries over to the new one, too: a
  Check against a Blob that the old file's last full read or an earlier
  mismatch ruled out gives `no_baseline` (`contradicted`, "not compared
  again", with nothing read) or a size mismatch, and a bundle check counts
  the path as *changed*, even when the new file holds that Blob. That is
  conservative, never a false match, and a Verify resolves it.
* **Listing freshness (§7.2).** A directory's listing is *stale* when a
  later observation of that directory shows an mtime or ctime different from
  the "after" metadata of its last complete listing.
* **"modified?"** A verified or plausible file whose current size, mtime,
  or ctime differs from the read that produced its content evidence is shown
  as *modified?* (`query::file_status`). Including ctime means `chmod`,
  `chown`, and new hard links also show as *modified?*. They lead to a Check
  suggestion, which then confirms the content cheaply. This is noisy but
  conservative.
* **Event order.** Root and anchor observations are applied at their event
  order. Listings and reads are applied as units at their start order:
  opened observation, then entries, then result. Attempts are strictly
  sequential, so this is equivalent to terminal order.

### 1.9 Check comparison targets (§6.1) — Simplified, with one extension

`Run::comparison_target` chooses the Blob to compare against *after*
opening the file, from the projection as of the last publication:

| Situation at the location | Comparison target |
| --- | --- |
| Opened inode = current occurrence, content verified or plausible | that Blob (`occurrence`) |
| Opened inode = current occurrence, content *changed* | the ruled-out Blob, never sampled (`compare_source = 'contradicted'`): a file up to 1 MiB is read in full, whatever its size, and identified; a larger one gets a size mismatch when its size differs, else `no_baseline` with reason "ruled out; Verify" (no purposeless sampling) |
| Opened inode ≠ current occurrence (replacement since the last scan) | the path's last known content: the occurrence's verified/plausible Blob, else its last verified Blob, else its predecessor's (`location_history`) |
| No current occurrence (new path, or a new epoch) | the last verified Blob at this path in **any** epoch (`location_history`) |

Comparison targets are never found through inode matches at other paths.
The extension is the cross-epoch lookup: the proposal allows comparing with
"the last verified Blob at that root-relative location". That is what makes
post-restore Checks useful (1.3).

**A requested Blob** (`Run::comparison`). When the request names a Blob
X for the file's path (1.5), or a bundle names one for it (1.17), X
replaces the table above. A Verify reads the whole file as always, and
the read records X; what the file holds is what the read recognizes. A
Check must not let X assert more than it tested, so what has been ruled
out at the occurrence is part of the projection, derived from published
evidence in order and so rebuilt by `project::rebuild`:

* **Ruled out at an occurrence, until its next full read,** are the
  Blobs that a confirmed size or sample comparison there has ruled out
  (`occurrences.ruled_out`; a full read empties it, a new occurrence has
  none), and, once a full read there has recognized A
  (`verified_blob_id`), every Blob but A (§6.1: "don't treat it as
  plausible when intervening usable evidence rules it out"). Both last
  until the next full read, whatever happens to the file's metadata
  meanwhile. So a file rewritten in place to X after a full read found
  A is not made plausible X by a Check: a requested or bundle comparison
  with X is "not compared again" (a bundle check counts the path as
  *changed*) until a Verify, as §7.3 treats a known contradiction. The
  usual Check of a verified file that was modified compares it with A
  itself and is unaffected. OPEN_QUESTIONS.md Q19 records this lifetime
  and the alternative.
* **A ruled-out Blob is never sampled** (§7.3), requested or the usual
  target of a *changed* file. A requested one is compared by size first,
  which is free and conclusive; with the same size a file up to 1 MiB is
  read in full, and a larger one gets `no_baseline`. The usual target of
  a *changed* file is compared by size only when the file is over 1 MiB:
  a smaller one is read in full and identified, whatever its size, as
  §6.1 runs Verify whenever the plan covers the whole file. Every such
  read, the full reads of the usual target included, records
  `compare_source = 'contradicted'` (a full read of a requested Blob
  records `requested`), so the evidence itself says that the Blob was
  already ruled out, with the reason; the expected-tree report (1.17)
  counts a size mismatch or `no_baseline` of the expected Blob as
  *changed*.
* **A contradiction stands until a full read.** A *changed* occurrence
  keeps its content state and Blob whatever a comparison with another
  Blob finds, and a match with a ruled-out Blob changes nothing.

With the opened inode being the path's current occurrence (the first row
covers the others), a Check with a requested Blob X does this:

| # | Occurrence | X | The scan | The projection records |
| --- | --- | --- | --- | --- |
| 1 | none, another object, or *unidentified* | any | compares: sizes, then a full read up to 1 MiB, else a sample against X's baseline | full read: *verified* as what it recognized; match: *plausible* X; mismatch: *changed* X, X ruled out |
| 2 | *verified* A | A, not ruled out | compares | match with metadata unchanged since the full read: stays *verified* A, the check recorded; mismatch (an edit, or bit rot that changes no metadata): *changed* A, A ruled out |
| 3 | a full read recognized A (*verified*, modified or not, *plausible* A, or *changed*) | not A | X is ruled out by that full read (row 7) | the content evidence stays; the check is recorded, and a size mismatch also rules X out by a comparison |
| 4 | *verified* A, modified since its full read | A | compares | match: *plausible* A; mismatch: *changed* A, A ruled out |
| 5 | *plausible* P, never read in full here | not ruled out | compares | match: *plausible* X; mismatch with P: *changed* P; with another Blob: the check only, X ruled out |
| 6 | *changed* C, never read in full here | not ruled out | compares | the check only, *changed* C stays; a mismatch also rules X out |
| 7 | any | ruled out (row 3, C itself, or any Blob a comparison ruled out since the last full read) | sizes first: a size mismatch; same size: a full read up to 1 MiB, else `no_baseline`; `compare_source = 'contradicted'` | the check only; a size mismatch with a *changed* file's own Blob refreshes its evidence |
| 8 | any | read in full (any Verify, a Check up to 1 MiB) | full read | *verified* as what it recognized: nothing is ruled out by a comparison any more, and every other Blob is ruled out by this read |

`tests/comparison.rs` has a test per row (`rule_1_…` to `rule_8_…`;
row 2 has two), and one that publishes hand-made samples which no scan
produces any more, a match with a Blob ruled out by a full read or by a
comparison, to keep those projection rules tested. Before requested
comparisons, the compared Blob was always the occurrence's own, so these
rules project such evidence as before, except that a *changed* file's
own Blob is now compared by size when the file is over 1 MiB.

### 1.10 Extractors (§4.2) — Simplified

* **Extractors of derived metadata.** `extract::registry()` lists what
  this build knows (the built-in `json` and `jsonl` and the converters,
  which render manifests, are 1.18's):
  * `sniff` (format detection from the first 8 KiB; version 2 recognizes
    common image, audio, and video containers) is streaming and in the
    default set. It runs on **every** full read: Verify reads, and the full
    reads Check performs for files up to 1 MiB. The proposal says
    extractors run only when a Verify request names them, and never during
    Check. `sniff` is cheap and a pure function of the bytes, so running it
    everywhere is harmless and keeps format information available for all
    content. Expensive extractors must not follow this pattern (see
    [PLANS.md](PLANS.md#5-recipe-adding-an-extractor)).
  * `thumbnail` is a seeking extractor and request-only, as §4.2 requires.
* **Selection.** A Verify request names request-only extractors with their
  settings (`ScanRequest::extractors`); the settings are validated and
  stored in canonical form, which is part of the identity. A Check or
  Inventory request that names extractors is refused, as are unknown or
  default extractors and one named twice; a CHECK constraint on `scans`
  keeps the selection empty for anything but Verify. Every full read of
  the scan runs them, Check's never.
* **No `scan_extractions` or `extractor_runs` tables.** The request's
  selection is `scans.extractors`; what ran, as `{name, version, config}`,
  is `scans.policy.extractors`. An output row in `derived_metadata` records
  its scan and read. The identity `(blob, extractor, version, config)` is
  unique, and a differing re-run records an `extractor_output_conflict`
  diagnostic and keeps the first result. A run that failed is a row in
  `extractor_failures` (below); a run that succeeded is its output.
* **Seeking extractors** (`Run::stream`, `Run::seek`) run after a complete
  read without I/O error has been hashed, on the same handle, before the
  final handle comparison, so a file that changes while one runs makes the
  read unstable and nothing of it is kept (§3.4). One runs only if it
  applies to the format `sniff` found and its identity has no result for
  the content yet, looked up by digest inside the catalog (§4.2). The
  write batch is committed first (1.6). A missing tool, a timeout, or
  another failure is a warning diagnostic on the accepted read
  (`extractor_tool_missing`, `extractor_timeout`, `extractor_failed`) and
  no output; it is not a gap, and the content result stands. The scan
  summary counts `extractor_runs` and `extractor_failures`.
  * The failure is also a row in `extractor_failures`, evidence like the
    diagnostic and written with it, in the read's savepoint: the Blob the
    read recognized, the identity that failed (name, version, config),
    the code, the scan, and the read. A diagnostic names the extractor
    only in the text of its message, and its version and configuration
    not at all; the Blob could be found only through the read whose
    savepoint wrote it. The backfill advisor (1.11) needs both, to leave
    alone content whose last attempt failed under the current identity.
    A failure to store or restore an output (an I/O error in the catalog
    directory) is only a diagnostic: the run itself succeeded, and a
    later Verify should try again.
  * Because a result that exists is never recomputed, and the one
    connection sees results of its own unpublished batch, conflict
    detection is not reached for a seeking extractor in practice. It stays
    as a guard; tests reach it by turning off
    `extract::Settings::skip_existing`.
  * A cancellation of the scan stops the program an extractor is running
    (below) and starts no other for the file. The content result stands,
    nothing of the stopped run is stored, a warning `extractor_cancelled`
    says so, and no `extractor_failures` row is written: nothing failed,
    and the backfill advisor must not take the content for one that
    cannot be rendered. The scan then ends cancelled, also when that file
    was its last.
  * Converters (1.18) are seeking extractors too, and run after the
    registry's, by the same rules. Their failures, and those of the
    built-in `json` and `jsonl` renderings, are `extractor_failures` rows
    as well; a converter's names it (`converter_id`), since its name may
    be a built-in extractor's, and the backfill advisor counts only rows
    without one.
* **External programs** (`tool.rs`) get the read's open handle as
  descriptor 3, which they reopen as `/dev/fd/3`, and never a path. There
  is no sandbox (Q17), but:
  * Each run gets a new private directory under `<catalog>/tmp/` as its
    working directory, `TMPDIR`, and `MAGICK_TEMPORARY_PATH`, removed when
    the run ends, however it ends; opening the catalog empties
    `<catalog>/tmp/` of what a dead process left. So no file a tool writes
    where it runs lands in the scanned tree, and temporary files, such as
    ImageMagick's disk pixel cache, which holds decoded content, stay
    inside the catalog's privacy boundary and do not pile up after a
    killed run.
  * It runs in its own process group. When the extractor's deadline (30 s
    for one file, all its programs together) passes, its standard output
    exceeds a cap, or the scan is cancelled (`tool::Limits::cancelled`,
    looked at about every 100 ms), the group gets `SIGTERM`, then
    `SIGKILL` once the program has exited or after a grace period of 1 s.
    So a cancelled scan, and a server stopping (which cancels its scan
    and starts no other, 2.1), wait at most about a second for a running
    program, not for its deadline. When the program exits normally, the rest of its group is
    killed, so nothing it started in the background survives it.
  * The program gets `PR_SET_PDEATHSIG`: if the scanner dies (a crash, a
    `kill -9` of the CLI), the program is killed too rather than left
    running without a deadline. Programs it started itself do not inherit
    that, and nothing kills its group then, so what a tool or a converter
    starts itself can outlive a killed scanner (a converter is itself the
    scanner's child, 1.18).

  A program that does not exist is reported as missing. The tool paths,
  `uv`, the deadlines, the grace period, the scratch directory, the
  manifest limit, and the skip switch are `Catalog::extraction`; the
  server and the CLI use the defaults, tests substitute scripts.
* **Thumbnails** (`thumbnail.rs`), setting `size` (16–1024, default 256),
  choose their tool from the `sniff` format:

  | Formats | Tool and output |
  | --- | --- |
  | PNG, JPEG, GIF, WebP, TIFF, BMP, PSD, HEIF, AVIF | `magick <coder>:/dev/fd/3[0] -auto-orient -thumbnail 'SxS>' … png:-`: the first frame, shrunk to fit, never enlarged |
  | PDF | `pdftoppm -png -singlefile -f 1 -scale-to S /dev/fd/3`: the first page, fitted into the box |
  | MP3, AAC, FLAC, Ogg, WAV, AIFF, MP4/M4A/MOV/3GP, Matroska/WebM, AVI, FLV, ASF, MPEG | `ffprobe` lists the streams; `ffmpeg` extracts the embedded cover (an attached picture), or else a frame of the first video stream chosen by its `thumbnail` filter, shrunk to fit |

  The output must be a PNG no larger than the size on either side. The
  encoders write no timestamps or text (`-strip`, `png:exclude-chunks`,
  `-orient undefined`; `-map_metadata -1` and `bitexact` for ffmpeg), so a
  re-run is byte-identical; the real-tool tests check that. Audio without
  a cover gives a result without an image, `{"source": "none"}`: not a
  failure, and not attempted again, so a later backfill advisor can tell
  "nothing to show" from "never tried".
* **The thumbnail's identity.** Its version is `1` followed by the version
  each tool reports, `missing`, or `unknown`:
  `1;magick=7.1.1-43 Q16 x86_64 22550;pdftoppm=25.03.0;ffmpeg=…;ffprobe=…`.
  Another build of any of the four tools, or installing a missing one, is
  another identity: the next thumbnail Verify makes a new result for every
  content it reads, beside the earlier one, and views show the newest
  (see Display).
  What the tools report does not cover the libraries they load (libjpeg,
  libpng, zlib); a library update that changes output goes unnoticed,
  because an existing result is not recomputed.
* **Artifacts** (`artifacts.rs`). An output too large for a payload is a
  file `<catalog>/artifacts/<blob id>/<extractor>-<h>.<ext>`, where `<h>`
  is 16 hex digits of a BLAKE3 hash of the version and configuration: one
  file per Blob and identity. PLANS.md put the version itself in the name;
  a thumbnail's version is long and holds arbitrary characters, so it is
  hashed. The file is written atomically and durably (a synced temporary
  file, a rename, and a sync of its directory, and of the directories
  above it that were just created) in the read's savepoint, before the
  row that refers to it; the row commits with the batch. If the row never
  commits (a crash, a rolled-back batch), the file is an orphan, which
  opening the catalog removes (`Catalog::swept`; `serve` reports it). The
  payload records `artifact` (the path relative to the catalog),
  `media_type`, `size`, and `blake3` of the file, so a differing re-run is
  a conflict, which writes no file. API responses leave the hash out: it
  is a fingerprint of the content, like the thumbnail itself. Artifacts
  are not rows, so no trigger guards them; they are written once per
  identity and replaced only as an orphan of the same name.
  * **A lost file** (deleted by hand, or a catalog restored without
    `artifacts/`) leaves its row in place. The artifact route then
    answers 404 while views still name the artifact. A result whose file
    is missing counts as absent when a Verify decides whether to run the
    extractor, so the next thumbnail Verify of that content runs it again;
    a re-run with the recorded hash writes the file back, and a differing
    one is a conflict and writes nothing.
* **Display.** `thumbnail` in entries and Blob detail names an artifact
  of one thumbnail result, `{blob, name, override}`, which
  `GET /api/blobs/{blob}/artifacts/{name}` serves: the Blob's own, or that
  of the Blob its thumbnail override names (1.13). §4.2 ("Corrections") has
  default views show the most recently created result for one Blob,
  extractor name, and configuration, but does not say which
  configuration. Views use the default one (`{"size":256}`) and, for a
  Blob without a result under it, the most recent result under any
  configuration. A Verify that asks for another size therefore changes
  nothing that views show for Blobs that already have a default-size
  thumbnail. Within the chosen configuration, the most recent result
  wins, also when it has no image: then no thumbnail is shown.
* **Omitted:** retraction, and running an extractor outside a scan (a
  Verify that names it is the backfill, which an advisor proposes, 1.11).
  The thumbnail override is a semantic record (1.13); the web UI shows
  thumbnails, asks for them, and sets overrides (3.4).

### 1.11 Advisors and accepted-action provenance (§10, §13.5) — Simplified

* **Computation.** Suggestions are computed on demand from the projection
  (`advise.rs`). They read no file content and write nothing; a test checks
  this.
* **Identity and staleness.** A suggestion's ID is a hash of its advisor and
  *action*. Acceptance recomputes all suggestions and proceeds only if the
  same ID is still offered; otherwise it returns 409.

  As a result, an identical action is accepted even if its supporting
  evidence changed since display. The provenance snapshot is the
  *recomputed* suggestion, so it reflects the evidence at acceptance rather
  than exactly what was on screen. The proposal asks for revalidation, which
  this does. A stricter variant would also compare `input_seq` and reject
  any change.
* **Provenance storage.** `action_provenance` stores the snapshot as JSON,
  evidence included. There is no `action_evidence` table of typed
  references. Scan requests reference provenance through
  `scans.provenance_id`, and semantic operations through
  `semantic_ops.provenance_id`.
* **Dismissal** lasts only for the browser session (`sessionStorage`).
  Dismissed suggestions return in a new session.

The advisors and their heuristics:

| Advisor | Proposes | Notes |
| --- | --- | --- |
| `first-scan` | Inventory of the root | Only before the first scan. |
| `read-failures` | Verify (retry) | Lists the causes (EACCES…); priority below content changes because retrying a permission error is pointless until access is fixed. |
| `changed-content` | Verify | Content ruled out by a size or sample comparison. |
| `modified-files` | Verify if the size differs, else Check | |
| `listing-gaps` | Inventory: unlimited depth for never-listed or replaced directories, depth 0 for stale or failed listings | |
| `possible-moves` | Verify files / Inventory directories | An ended occurrence whose inode appears at another path afterwards. Those paths are excluded from the generic suggestions. A recursive Inventory lists a renamed directory fully, so a directory rename usually surfaces as per-file move suggestions. |
| `unidentified-files` | Verify | Compacted to a directory target (depth 0) when every file of a directory needs it. |
| `plausible-only` | Verify | Files known only by sample match, e.g. after a restore. |
| `overdue` | Verify | Verification older than the horizon (default 730 days). |
| `lineage-successor` | Create a Lineage or add a revision | A path verified as Blob A and later as Blob B, now verified as B, with no existing revision B after A. At most 50. |
| `name-sequence` | Create a Lineage | Files in one directory whose names are equal after removing bracketed parts and replacing digit runs with `#`, the stem keeping at least 6 letters. Groups of 2–20 distinct Blobs, none already in a Lineage, ordered by natural sort. At most 100. A heuristic: it also proposes "Part 8 / Part 9"-style series. |
| `thumbnail-backfill` | Verify, naming the `thumbnail` extractor | Verified files whose content lacks a thumbnail, once thumbnails are in use; the rules follow. The lowest priority of all. |
| `bundle-checks` | Check or Verify that names a bundle, of one base | A base of a current bundle where its files changed since its latest check, or whose latest check is unresolved; the rules follow. After every advisor about files whose content is in doubt, before the thumbnail backfill. |
| `sidecar-links` | Link statements | A sidecar manifest of one record linked to the one verified file beside it that its name describes; one suggestion per directory, at most 100. The rules follow. With the name sequences, after everything about evidence. |

The backfill advisor (`thumbnail-backfill`; PLANS.md section 5, step 6)
follows rules set after the review of the thumbnail backend:

* **Only where thumbnails are in use.** It proposes nothing until the
  catalog holds a `thumbnail` result, under any settings, so a user who
  never asks for thumbnails is never asked to.
* **Candidates** are current files that are *verified* (not modified, no
  failed last read) whose Blob has no `thumbnail` result under the
  default settings (`{"size":256}`), of any version. The version includes
  those of all four tools, so an advisor that compared versions would
  propose re-verifying the whole archive after every tool upgrade. A Blob
  with a result only at another size is a candidate: views prefer the
  default size. One file per Blob is proposed, the first by path, since
  the extractor runs once per content anyway.
* **Only formats the extractor handles,** decided by `thumbnail::applies`,
  the predicate the extractor itself applies to the size and the `sniff`
  format. A Blob without a `sniff` result under the current `sniff`
  version is no candidate: its format is unknown until it is read again.
  A result without an image (audio without a cover) is a result, so such
  content is not proposed again.
* **Converging on failures.** A failed run stores no result, so its
  content would be proposed for ever. A Blob whose most recent attempt
  under the default settings failed (`extractor_failures`, 1.10) under
  the current identity is left out, and the uncertainty says how many
  were. The current identity is the one the catalog last recorded: the
  `thumbnail` entry of `scans.policy.extractors` of the most recently
  started scan that named the extractor. A scan records it when it
  starts, from what the tools report then, whether or not a tool runs
  afterwards. So a Blob left out is proposed again once a Verify with
  thumbnails has run with changed tools, for example after a missing one
  was installed; a tool changed since that scan goes unnoticed until the
  next one, and the uncertainty says so. The advisor reads the catalog
  only: it runs no program, and its suggestions follow from retained
  facts (§10).
* **The action** is a Verify of those files, compacted to a directory at
  depth 0 where every file in it is proposed, that names
  `{"name": "thumbnail", "config": {"size": 256}}`. A scan action's
  `extractors` are part of its ID. Acceptance queues the scan with them,
  in the savepoint that records the provenance, as for any scan
  suggestion.

The bundle advisor (`bundle-checks`; PLANS.md section 2) keeps bundle
checks current, under rules the coordinator set:

* **Where.** For each current bundle, each base where it was declared
  (its `base`) or has been checked.
* **A Check where newer evidence exists.** When a publication after the
  bundle's latest check at the base, or at a declared base never
  checked, after its declaration, changed what the catalog holds about
  one of its paths under the base (`newer_evidence`, 1.17), it proposes
  a bundle Check of the base. The declaration's publication is the
  statement's `evaluated_seq`, or, for a statement that named every Blob
  and so resolved nothing, the last publication of a scan that finished
  before it was accepted. A scan that sees the files again unchanged, of
  any kind, is not newer evidence: a routine Verify of a tree proposes
  no bundle check, and bundles that nest or overlap do not set each
  other off. (04b's rule counted any later observation of the paths;
  with nested bundles, each one's check was newer evidence for the other,
  for ever.)
* **Else a Verify where the latest check is unresolved.** Some path
  could not be decided: a read failed or was unstable, a location could
  not be confirmed, a directory was not listed usably. A Verify reads
  every file in full and lists every directory. Like a retried read
  failure, it is proposed again while the cause persists. Not while the
  catalog shows the base unlistable: no current directory occurrence
  there, or one whose latest listing failed (a listing issue). That is
  the `listing-gaps` advisor's to settle; once a later scan has listed
  the base, the Verify is proposed as before.
* **Else nothing.** In particular a `damaged` bundle with no newer
  evidence gets nothing: no scan repairs it. The Bundles tab counts such
  bundles on its tab instead (3.4).
* **A base the bundle left.** Where nothing of the bundle is at a base
  any more (no current occurrence at any of its paths under it), the
  Check above is proposed once, after its files there ended, and records
  what is left. No Verify follows: a check at a base that no longer
  exists finds every path unresolved, since absence needs a listing
  (1.17), and every later one would too; one at an emptied directory
  finds them missing, which is damaged. A base checked after the bundle
  left but before any listing showed its files gone still has them as
  current occurrences; that check's listing of the base failed, so no
  Verify follows while it shows so (above), and once an Inventory lists the directory
  above, the files that ended are newer evidence for one Check. The coordinator's rule named the
  declared base, and a check that found every path missing; a removed
  base gives unresolved instead, and a base where the bundle was checked
  and which it then left is the same case, so the rule covers every base
  where nothing of the bundle is.
* **The suggestion.** One per bundle and base. Its evidence is, for a
  Check, the paths that changed since, with the publication of the
  change, of a new file there, or of its end, and for a Verify, the unresolved paths with the
  report's reasons. Priority 5: after the advisors about files whose
  content is in doubt (1 to 4), before the thumbnail backfill (7). Its
  action is a scan whose `bundle` names the statement, with the base as
  its one directory target of unlimited depth; `bundle` is part of the
  action and so of the ID, as `extractors` are, and acceptance queues
  the scan with it, in the savepoint that records the provenance.

The sidecar advisor (`sidecar-links`; PLANS.md section 3)
proposes linking a manifest to the file beside it that it describes,
under rules the coordinator set:

* **Candidates.** A manifest M whose Blob is held by a current, verified
  file at `dir/m` (verified, and no failed last read), and a current
  regular file `dir/f` in the same directory, whatever its evidence,
  `f` ≠ `m`, where
  `f`'s name without its last extension, or `f`'s whole name, equals
  `m`'s name without its last extension or is a prefix of it that ends
  at a dot: `x.json`, `x.info.json`, and `x.mp4.json` each describe
  `x.mp4`; `x.json` does not describe `xy.mp4`. Names compare as bytes,
  case and all. Two readings of the rules: `m` must have an extension
  (the part after its last dot, which is not its first byte), and a
  verified file whose Blob has any manifest is "itself a manifest" and
  so never the described file: of two sidecars of one stem, `x.json`
  and `x.info.json`, each describes `x.mp4` once both are manifests, and
  while `x.json` is no manifest, `x.info.json` describes two files and
  nothing is proposed. **Ambiguity counts every current regular file**
  (a decision after the review): `z.json` beside `z.mp4`, verified, and
  `z.mkv`, only listed or unidentified, describes two files, and nothing
  is proposed; so does a sidecar beside a file whose content was a
  manifest and may have been modified since, which could be anything.
  The earlier rule, counting verified files only, proposed `z.json →
  z.mp4`, and verifying `z.mkv` later withdrew the proposal but not a
  link already accepted.
* **Only where the answer is unambiguous and new.** Exactly one `f`
  qualifies for `m`, and it is verified; a `path` line naming `f` resolves now (the rules of
  1.17, so that what is proposed is what a statement accepts: a file
  stays verified by status after a listing that could not read its
  metadata, and a line naming it is then `evidence_unresolved`); and no
  current statement naming M links `f`'s Blob already, with any line
  (a record, an entry, or the manifest as a whole). Only a manifest of
  exactly one record is proposed: the link is to the manifest as a
  whole, which for one record is unambiguous. **Nothing for a manifest of
  more than one record** (or of none): a sidecar that lists several
  things describes them record by record, and which record names `f` is
  not a question a file name answers; *Link files…* in the UI and
  *Link a file…* on a record do that.
* **The action** is `link_statements`: one statement per manifest and
  file, not a bundle, `base` the directory, one `path` line without
  `record` or `entry`; the submitter is the advisor, `sidecar-links`
  and `ADVISOR_VERSION`, with its rule in words as the configuration.
  One suggestion per directory covers all its pairs, the evidence an
  item per pair (the described file, and its sidecar), capped as usual.
  The action names each manifest, base, sidecar, file, and the file's
  Blob, so the suggestion's ID changes when the file's content does.
* **Acceptance** (`advise::accept`, `POST /api/suggestions/{id}/accept`)
  recomputes the suggestions and requires the same ID, as for any
  suggestion, then submits every statement through `links::submit` in
  one atomic section with the provenance of the acceptance, each
  statement's operation naming it. If a line no longer resolves, nothing
  is recorded, the provenance included, and the acceptance fails as a
  stale suggestion (409) with each statement's reasons.
* **Convergence.** Accepted, each pair is linked by a current statement
  naming its manifest, so it is not proposed again; withdrawing the
  statement makes the pair eligible again. The suggestion that proposes
  it again has the ID it had before only if its directory's set of pairs
  is otherwise the same: the ID is a hash of the action, which lists
  every pair of the directory.
* Priority 6, that of the name sequences: after everything about
  evidence and bundle checks, before the thumbnail backfill. It reads the
  catalog only and runs nothing.
* **Cost.** A sidecar's candidates are looked up, not compared with
  every file of its directory: the directory's files are indexed by
  name and by name without the last extension, and a sidecar's stem and
  each prefix of it that ends at a dot are looked up in both. A
  directory of 3,000 videos with 3,000 sidecar manifests took 2.3 to
  2.8 s per computation of the suggestions (release build, `filestore
  suggest`), on every `GET /api/suggestions` and every acceptance; it
  takes 0.23 to 0.28 s, most of it the other advisors and resolving the
  3,000 paths.

### 1.12 Command acceptance (§10.1) — Simplified

**Prototype.** There are no server-issued witnesses. A mutating request may
carry a client-generated `request_id`. `ledger::run` stores the operation, a
hash of the canonical JSON payload, and the result in the same savepoint as
the operation. An identical retry returns the stored result; reusing an ID
with a different payload is rejected (409). A failed first attempt records
nothing.

Only scan submission, suggestion acceptance, Lineage creation, adding a
revision, link statement submission, the dismissal of a bundle's check
and its undoing, and converter registration go through the ledger. Tag
operations are naturally idempotent or protected by uniqueness, and
renames are idempotent; so is withdrawing a statement. A statement's
request ID is a query parameter, since its JSON Lines body is the
statement, and the payload compared is the body's text. A rejected
statement records nothing, so its retry is evaluated anew.

**Impact.** Safety depends on the client reusing the same ID for retries
(the web UI generates one per user action and retries once with it). A
client that mints a new ID per retry could create duplicates. A witness
issued by the server would prevent that; for a single local UI the client
ID suffices.

### 1.13 Semantic records (§11) — Simplified

* **Tags.**
  * Each hierarchy is an exclusive tree. Top-level tags have no parent: the
    hierarchy itself acts as the single root the proposal asks for.
  * Tag names are exact, case-sensitive Unicode, unique among siblings, and
    may not contain `/`, which display paths use as separator.
  * Tags can be created and renamed. Reparenting, tombstoning, and merging
    are omitted.
  * One `tag_assignments` table with a `target_kind` column replaces the
    three per-target tables. The primary key enforces one tag per target and
    hierarchy; the polymorphic `target_id` has no foreign key (dashed in the
    diagram).
* **Unidentified content cannot be tagged** (§11). The API takes Blob IDs,
    and a Blob exists only after a full recognition. The UI additionally
    offers tagging only for *verified* files: for a *plausible* or
    *modified?* file it would be tagging the expected content, not
    necessarily what the file now holds.
* **Lineages and revisions.**
  * Revision parents form a DAG within one Lineage. Creating a revision
    cannot create a cycle; parent edits are checked against descendants.
  * The same Blob may appear repeatedly in a Lineage. Revisions and
    Lineages are tombstoned, never deleted.
  * `revision_sources` (the observations that motivated or manifested a
    revision) is omitted. When a revision came from a suggestion, its
    origin is in `action_provenance`; otherwise it is not recorded.
* **Operation log.** Every semantic change writes a `semantic_ops` row with
  a JSON array of `{entity, before, after}` changes in the same transaction,
  instead of `semantic_changes` rows. The actor is always `local-user`.
* **Thumbnail overrides** (`semantic.rs`, §11 and Q18). "The thumbnail
  shown for Blob X comes from Blob Y" is a row of `thumbnail_overrides`
  (§13.6's `blob_thumbnail_overrides`), at most one per Blob; clearing
  deletes the row. Setting one (`set_thumbnail_override`) and clearing it
  (`clear_thumbnail_override`) are semantic operations whose change has
  the entity `{"thumbnail_of": X}` and the Blob IDs of Y before and after
  (null without an override). Both X and Y must be Blobs the catalog
  knows, and Y not X. Setting the same override again, and clearing when
  there is none, change nothing and log nothing.
  * **Y without a thumbnail** (Q18). The prototype refuses the
    override (409), with a message that names the remedy: Verify a file
    that holds Y with the thumbnail extractor, or, when Y's content gave
    no image or is of a format the extractor does not handle, choose
    another Blob. "Has a thumbnail" means what views would show as Y's
    own. The choice is one constant, `ACCEPT_OVERRIDE_WITHOUT_THUMBNAIL`.
    The alternative is to accept, and show X's own thumbnail until Y has
    one, which is what the display rule below does with such an override.
  * **Display.** Every view of X resolves the override first: Y's own
    thumbnail, chosen by the rule for a Blob's own (1.10, Display), and
    X's own while Y has none, as when Y's newest result has no image.
    Overrides are not followed further: Y's own override does not change
    what X shows. The override belongs to the content, so every
    occurrence of X shows it, and it keeps working after Y's files have
    left the tree, because the artifact is in the catalog under Y's ID.
    `thumbnail.override` says that a view shows another Blob's artifact,
    and Blob detail's `thumbnail_override` names Y whether or not Y has a
    thumbnail now.
* **Root adoption** is logged as a semantic operation. The proposal treats
  binding activation as its own record kind.
* **Link statements** (1.17) are semantic operations too:
  `submit_link_statement`, whose changes are the new statement (`before`
  null, `after` its header, counted links, and evaluated publication) and,
  for a replacement, the superseded one (`{"status": "current"}` to
  `{"status": "superseded", "superseded_by": …}`); and
  `withdraw_link_statement` (`current` to `withdrawn`).
* **Registering a converter** (1.18) is a semantic operation,
  `register_converter`, whose change has the entity
  `{"converter": name, "version": version}`, no before value, and after
  it the script's size in `bytes` and `lines`; the text is in the
  converter's row, which names the operation. Registering the same text
  again changes and logs nothing.
* **Dismissing a bundle's check at a base** (1.17) is a semantic record,
  at most one row per bundle and base in `bundle_dismissals`, naming the
  check (its scan) it dismisses: `dismiss_bundle_check` (before null, or
  the scan of a check dismissed there earlier; after the scan) and
  `undo_bundle_check_dismissal` (before the scan, after null), which
  deletes the row, like clearing a thumbnail override. Dismissing the
  same check again, or undoing when nothing is dismissed, changes and
  logs nothing.
* **Assignment conflicts.** The proposal wants different selections from
  one hierarchy across Blob, Lineage, and revision scopes shown as
  conflicting contextual assignments. The prototype shows each scope's
  assignments where that object is displayed, but has no combined view that
  highlights such conflicts.

### 1.14 Identifiers and paths — Extension

* **Public IDs** are 128 random bits in lowercase base32 with a type prefix
  (`blob_`, `scan_`, `lin_`, `rev_`, `tag_`, `hier_`, `op_`, `stmt_`,
  `manifest_`, `epoch_`, `archive_`) rather than 256-bit values.
  Converters have no public ID: their name and version, unique and
  immutable, name them. 128 bits is ample for
  unguessability and uniqueness, and the prefix makes IDs self-describing in
  logs and the UI.
* **Locations.** `locations` interns every root-relative path as a byte
  string with its parent and name. Observations reference a location rather
  than deriving paths from observation ancestry; `parent_obs_id` is still
  recorded.
* **Text form of byte paths** (`pathenc.rs`), which the proposal left open.
  Valid UTF-8 passes through, `%` becomes `%25`, and any invalid byte
  becomes `%XX`. It is lossless and readable for ordinary names.

### 1.15 Verification freshness (§6.4) — Simplified

**Prototype.**

* **Horizon setting.** One setting, `verify_horizon_days` (default 730).
* **Overdue status.** A file is *overdue* when it is verified and its last
  verification is older than the horizon. Overdue is derived at query time,
  not stored.
* **No score curve.** There is no freshness score; dates and the overdue
  flag are shown instead.
* **Plausible files** are not marked overdue; they have their own Verify
  suggestion.
* **Overdue counts** in subtree aggregates refresh at least hourly.

### 1.16 Process model and exclusive access (Q16) — Equivalent

**Prototype.**

* **One server process.** It holds an exclusive `flock` on
  `<catalog>/lock` for its lifetime. CLI commands take the same lock, so
  they cannot run while the server holds the catalog.
* **One worker thread.** Inside the process, a single worker thread owns
  the SQLite connection and runs every job — queries, semantic operations,
  and scans — in FIFO order. A scan therefore has exclusive access, and
  requests submitted during it wait.
* **What bypasses the worker.** `/api/status`, scan progress, and
  cancellation use shared memory and never touch the database.
* **The UI during a scan.** It keeps showing already loaded data and defers
  background refreshes until the scan ends. Proposal §9.1: "a frontend may
  display already loaded data with its original age."

### 1.17 Link statements and bundles (§12.2–12.3, §13.6, Q13–Q14) — Simplified

**Prototype** (`links.rs`, `report.rs`, `bundles.rs`).

* **Manifests** (1.18). A header's `manifest` must name an existing
  manifest (`unknown_manifest`); a statement that is not a bundle must
  name one, and a bundle may. Lines may then give `record` and `entry`
  under §12.2's rules: a named record must exist (`unknown_record`);
  `entry` without `record` is allowed only in a manifest of one record,
  which it then refers to (else `invalid`, or `unknown_record` for a
  manifest without records); a named entry must be a SQLite JSON path,
  checked as SQLite parses one (`manifest::check_path`: SQLite itself
  stops at the first step that finds nothing, so a malformed rest would
  go unnoticed), and must resolve in the actual record (`entry_unresolved`).
  **What "resolves" means** (the brief left it open): the path names an
  element of the record, a JSON `null` included: SQLite's `json_type` is
  not NULL, where `->>` would give NULL for both a missing element and a
  JSON null. A link stores `record` and `entry` as given. The entries a
  statement names are looked up per record, in one query with the record
  bound once: a statement may name thousands of entries of one large
  record (a `json` document), and reading it from its table for each
  would copy it each time. The manifest's own Blob is linked to nothing
  by being named; only lines link, and a line may name the manifest's
  file. `replaces` may cross kinds: Q14's bundle without a manifest
  superseded by one that names it is a test (`tests/manifest_links.rs`),
  and the UI's *Link files…* offers it (3.4). An accepted sidecar
  suggestion submits its statements through `links::submit` too, with
  the acceptance's provenance on each operation (1.11).
* **Submission.** A statement is JSON Lines, given to
  `POST /api/link-statements` (through the ledger, 1.12) or to
  `filestore link` on standard input. Paths and `base` use the text form
  of 1.14. `links::submit` parses the header and every line, applies
  every rule of §12.2 and §12.3, looks up the Blobs and the replaced
  statement, and resolves paths, collecting every failure with its line;
  any failure rejects the statement before anything is written. The core
  returns the failures structured, as the CLI prints them; the API's 400
  lists them in its message, on one line, and as data in `failures`
  beside it (each with its line, reason, the line's `path` as given, and
  the explanation), since a path can hold the separators of the message.
  **Simplified:** §12.2 lists every failing line, and a statement can have
  hundreds of thousands. All failures are counted (`failures_total`, and
  the failing lines in the message), but only the first 1,000 by line are
  kept (`links::FAILURES_KEPT`, also bounding memory while they are
  collected), and the message names the first 20; the CLI prints the
  1,000. To see the rest, fix those and submit again. Duplicate
  lines are lines equal as JSON objects. A statement needs at least one
  line after its header, and in a bundle a path names a file, so it is
  not empty and no other line's path lies below it: such a bundle could
  never be intact, so the later of the two lines is rejected, naming
  both. Where the header is not a JSON object, the lines are checked
  only for what does not depend on it.
* **Path resolution** reads the occurrence projection only, never the
  filesystem, and never starts a scan. In the active epoch, the path's
  current occurrence must be a file (`location_unknown`) verified by a
  full read at a confirmed location (`verified_read_id`; else
  `occurrence_unidentified`); its content must not have been ruled out as
  that Blob (`content_contradicted`); its latest observation must agree
  with the verifying read's opened observation in inode, size, mtime, and
  ctime, and its content evidence must still be that verification (a
  later plausible or ruled-out other Blob means it changed:
  `modified_since_verification`); it must have no `issue` and no
  `meta_issue` (`evidence_unresolved`); and with `observed_since`, its
  `last_seq` must be at least that (`observation_too_old`). The first
  rule that fails gives the reason. A resolved link records the verifying
  read and the occurrence's latest observation (`last_obs_id`), the one
  that rule compares and so the one that showed the file unchanged;
  the plan named the verifying read's opened observation, which is the
  same until a later scan observes the file again. The statement records
  the latest publication as `evaluated_seq` when a path was resolved,
  and none when every line named its Blob. `links::files_below`
  (`GET /api/files`) applies the same rules, in the same function, to
  every current file below a directory, so that a frontend declaring a
  directory a bundle can say beforehand which files would fail and why.
  It also lists the directories below whose contents are not established
  (unlisted, stale, or on another filesystem), whose files a statement
  made from the list would miss. The statement's own resolution stays
  the authority: evidence may change in between.
* **Schema.** `link_statements` and `manifest_links` (§13.6's names),
  with shorter column names (`base` as root-relative bytes,
  `observed_since`, `evaluated_seq`, `semantic_op_id`). Immutability and
  the replacement rules are triggers (1.7). Current links are those of
  statements neither replaced nor withdrawn; a statement is current or
  not by query, with no status column.
* **Replacement and withdrawal** are semantic operations (1.13).
  Withdrawing a withdrawn statement changes and logs nothing, like other
  idempotent operations; withdrawing a superseded one is refused (409),
  since the one that replaced it is what counts.
* **Checking a bundle.** `ScanRequest::bundle` (`scans.bundle_statement_id`,
  §13.1's comparison reference) names a current bundle; the request is a
  Check or Verify with one directory target, the base, of unlimited depth.
  A limited depth would leave deeper paths unresolved, so it is refused
  rather than allowed. The scanner compares the file at each of the
  bundle's paths under the base with the bundle's Blob, as for a requested
  comparison Blob (1.9), wherever the walk reaches it.
* **The expected-tree report** (`report.rs`, §3.3's classification) reads
  only the evidence of the scan that checked the tree: the final listing
  and read attempt at each path under the base, never the projection. A
  read decides a path it reached: a match needs a confirmed location;
  other recognized content, a size or sample mismatch with the expected
  Blob, a read that records the expected Blob as already ruled out there
  (1.9), or something that is not a regular file is *changed*; anything
  else *unresolved*. A path that was not read is decided by walking the
  listings from the base: *missing* where a complete, stable, confirmed
  listing shows it, or a directory above it, absent or not a directory;
  *changed* where such a listing shows another type at the path;
  otherwise *unresolved*, as below a directory the scan did not list
  usably or a base it could not list. Regular files the mapping does not
  list are *added*; other unexpected entries, and a non-directory where
  the mapping has a directory, are listed as structural differences; and
  directories whose contents the scan did not establish are listed as
  unlisted. **Omitted** for now, for the restore report of step 4: the
  exception budget and thresholds, exceptions by top-level directory,
  byte counts, and the number of distinct matched Blobs.
* **The state** follows §12.3's table, with `damaged` before
  `unresolved`: one changed or missing path makes a bundle damaged even
  where others are unresolved. The API spells the second state
  `plausibly_intact`.
* **Stored as a rebuildable view.** A bundle check is a function of the
  published scan's evidence and the immutable statement, so it is
  neither evidence nor a record: `bundle_checks` is written in the
  publication transaction by `project::apply_scan`, has no triggers, and
  is deleted and recomputed by `project::rebuild` (1.8). A scan that is
  not published has none. Views show the latest check at each base, by
  publication sequence. Scans that do not name the bundle never update
  it, so every view of a check adds `newer_evidence`, computed when read
  and never stored: whether a later publication changed what the catalog
  holds about one of the bundle's paths under the base. It says that the
  check may be out of date, not what changed.
* **What "changed" means** (DESIGN.md §10: "an expected path of a bundle
  holds different content"). An occurrence at the path began or ended, or
  its kind, size, or timestamps, its content state (verified, plausible,
  changed, unidentified) or Blob, the metadata of the read behind that
  content evidence (which decides *modified?*), the Blobs ruled out there,
  or its issue changed. The Blobs ruled out are the effective set: every
  Blob but the one the last full read recognized, with any a comparison
  ruled out since; not the stored list (`occurrences.ruled_out`), so
  storing a Blob that the last full read already ruled out, or emptying
  the list in a full read that recognizes the same Blob again, is no
  change. Observing the file again with the same metadata
  and reaching the same conclusion is no change, whatever the scan; so is
  recording another comparison (`check_result`), which otherwise would
  let overlapping bundles that expect different Blobs at one path set
  each other off. The projection keeps, per occurrence, the publication
  of its last such change (`occurrences.changed_seq`, set when it begins
  and when `project.rs` changes one of those columns to another value),
  and `newer_evidence` is one query, as before: an occurrence at one of
  the bundle's paths whose `changed_seq` or `ended_seq` follows the
  check. What the catalog held at the check is thus established from
  published evidence in publication order, never from times, and
  `project::rebuild` gives the same column (the snapshot compares it).
  Re-deriving it at query time from evidence rows instead would mean
  re-running the content rules of 1.9 per path. A schema change: an
  older catalog needs a fresh one.
* **Dismissing a check.** A check made at the wrong directory (the
  parent of the real base, picked by mistake) is `damaged`, and so is
  one at a directory the bundle left and that was emptied; nothing in the
  evidence will change that, so the bundle would show as damaged for
  ever. A user can dismiss the check at that base (1.13), if it is
  damaged or unresolved (dismissing a healthy one would hide later damage
  there): while it is the latest check there, the views do not show the
  bundle at the base. The
  check's `dismissed` is set, the location view does not mark the
  bundle's links as applying under that base, a line's `files` leave it
  out, the advisor proposes nothing there, and the UI hides the base
  unless asked and does not count it as damaged. The check and its report
  are untouched: `bundle_checks` stays a rebuildable view of evidence, and
  the dismissal names its scan, which a rebuild keeps. A later check at
  the base is not covered, so checking there again shows it again.
  Schema change: `bundle_dismissals`; an older catalog needs a fresh one.
* **Where a bundle occurs.** §12.2 marks the links of "a bundle that
  occurs at the file's Location" without saying when a bundle occurs at a
  directory. The location view marks a bundle's link when the file sits
  at the link's path under a directory where the bundle was declared (its
  `base`) or has been checked, and gives that check; the state says how
  well it occurs there. A file whose status is *changed* shows no links:
  its Blob is the one ruled out. The UI shows them (3.4).

* **What a link names, in views.** A link in Blob detail, the location
  view, and a statement's detail carries its manifest, `record`, and
  `entry`, and the JSON value it names: the entry's, or without an entry
  the whole record's (an extension: the plan named the entry only, and a
  record-only link names its record), when its text is at most 4 KiB
  (`manifest::VALUE_LIMIT`), else `value_omitted`. A container whose
  stored form exceeds 8 KiB is not rendered to find out. A link to the
  manifest as a whole carries none. One response inlines no more than
  the values of its first 1,000 links that name a record or an entry
  (`VALUES_PER_RESPONSE`), in order, until 256 KiB of value text
  (`VALUE_BYTES_PER_RESPONSE`); every later value is `value_omitted`
  too, and the links after the first 1,000 are not looked up at all, so
  a statement of 20,000 lines into one large record costs 1,000 lookups.
  Before this limit, statement detail, Blob detail, and the location view
  of such a statement gave 12 to 14 MB.

**Impact.** A user can freeze a verified directory as a bundle, check it
wherever it is, and see a change, a deletion, or a file that cannot be
read as `damaged` or `unresolved`, with the paths and reasons. The
`bundle-checks` advisor proposes checking a bundle again where later
scans have seen its files, and a Verify where its latest check is
unresolved (1.11). Statements that name a manifest say what files are:
a sidecar's record, an item's file list, an entry inside a record.

### 1.18 Manifests and converters (§12.1, §13.4, Q12, Q17) — Simplified

**Prototype** (`manifest.rs`, `converter.rs`, and the read in `scan.rs`).
OPEN_QUESTIONS.md Q17 records the six decisions this follows; the choices
below are where they left room.

* **Requests.** A file target of a Verify names renderings in `manifests`
  (`scan::Target`): `{"extractor": "json" | "jsonl"}`, or
  `{"converter": name, "version": version, "config": {…}}`. Submission
  refuses them in a Check or an Inventory and on a directory target, a
  built-in with a version or a configuration, a converter without its
  version, a configuration that is not an object, and a converter not
  registered under that name and version (404). Requests are sorted and
  each kept once; a file named twice renders what either target asks; a
  file target that names some is kept beside a directory target that
  covers it, and they apply wherever the scan reaches the file. The scan
  row's `targets` is the durable record of the decision, also when
  rendering fails, and `scans.policy.manifests` lists the identities
  asked for. **No `scan_extractions` table** (as in 1.10): a request
  names a converter by name and version, which are unique and immutable,
  and §13.4's `converter_id` on the request is not needed for that.
* **Identity** (decision 1). A manifest's identity is `kind` (`builtin`
  or `converter`), `name`, `version`, and the canonical `config`, unique
  per Blob; a converter's manifest also has `converter_id`, which a
  trigger checks against its name and version. The built-ins' version is
  `1`, and they take no configuration (`{}`). The planned table had no
  `kind`: with it, a converter called `json` is another identity.
* **Records** (decision 4). A record is one JSON value, parsed strictly
  by serde_json (no comments, trailing commas, `NaN`, unquoted keys).
  `jsonl` splits on `\n` with the final one optional; **a line may have
  JSON whitespace around its value**, so `\r\n` line ends pass (the
  stricter reading would refuse them; JSON's own grammar allows the
  whitespace, and so does jsonlines.org), and a line of whitespace only
  is blank and fails. `json` is one value; an empty file is none and
  fails. Each record is converted by SQLite's `jsonb()` while rendering,
  so SQLite's own limits (1,000 levels of nesting) fail the rendering, not
  its admission. Records are stored as that JSONB: numbers keep their
  text (a 30-digit integer stays exact), objects their key order and any
  duplicate keys, and a view gives the record back as JSON text as
  stored (`json(data)`; the API passes it through as raw JSON, serde_json's
  `raw_value` feature).
* **The built-ins** are fed by the read loop like streaming extractors,
  but are not `StreamExtractor`s, since they make records, not a payload:
  when the file has a built-in rendering, the loop keeps its bytes, up to
  `Settings::manifest_limit` (64 MiB), and they are rendered after a
  complete read without an I/O error. A larger file gives a diagnostic
  and no manifest. They render on every Verify that asks, and admission
  then finds the same records (below).
* **Converters: registration** (decision 6). `converter::register`, a
  semantic operation (1.13) through the ledger in the API. Names and
  versions are 1 to 64 lowercase ASCII letters, digits, `.`, `_`, and
  `-`, starting with a letter or digit: they appear unchanged in routes,
  file names, and command lines. A script is refused when it is empty or
  blank, larger than 1 MiB (`converter::MAX_SCRIPT`), or without exactly
  one PEP 723 `# /// script` block (`converter::check_metadata`, a text
  check by PEP 723's rule for finding blocks; uv would refuse it on every
  run, and converters are not removed); it is UTF-8 by
  being a JSON string, and the CLI refuses other bytes. The same name,
  version, and text again changes nothing; other text is 409. Nothing is
  run.
* **Converters: running** (decisions 2 and 3). A converter is a seeking
  extractor, run after the registry's on the same handle, and skipped for
  content that has its manifest. The stored text is written to
  `<catalog>/converters/<name>/<version>/<name>.py` (again whenever the
  file differs; a directory per name and per version, since a name and
  version joined by `-` could collide: `a-b` 1 and `a` `b-1`), and three
  programs run through `tool::run`:
  1. `uv sync --no-config --quiet --script <that file>` makes or updates
     the script's environment from its inline metadata, installing its
     dependencies on first use;
  2. `uv python find --no-config --script <that file>` names the
     environment's interpreter;
  3. that interpreter, if it is in the environment uv prepared for the
     script, runs the file, with the configuration as its only
     argument, the managed file as descriptor 3, `PYTHONHASHSEED=0`,
     `PYTHONUTF8=1`, `PYTHONSAFEPATH=1`, and, as `uv run` would set them,
     `VIRTUAL_ENV` and the environment's `bin` first on `PATH`.

  **Not `uv run`**: `uv run`
  starts Python as a child of its own, and `PR_SET_PDEATHSIG` does not
  pass to it, so a killed scanner took uv with it and left the converter
  running under PID 1, with no deadline, holding the managed file; and
  nothing stopped it when the scan was cancelled or the server stopped.
  Now the interpreter is the scanner's own child, in a process group of
  its own (1.10), and so:
  * when the scanner dies, however it dies, the interpreter is killed;
  * at the deadline and when the scan is cancelled (a server stopping
    cancels its scan, and starts no other, 2.1), its whole group, what
    the converter started included, gets `SIGTERM` and then `SIGKILL`;
    when the interpreter exits, the rest of its group gets `SIGKILL`;
  * what still is not covered: programs the converter starts itself
    outlive a scanner that crashes or is killed, because the death signal
    does not pass to them and nothing is left to kill the group (the same
    holds for the uv steps' own children).

  A script registered without a PEP 723 block, before registration
  refused one, fails before uv runs, with a diagnostic that says to
  register a new version whose script has one. Why the rest is so, with
  uv 0.13.10:
  * uv keeps a script's environment under `~/.cache/uv/environments-v2/`
    by the script's path. Writing the text into each run's scratch
    directory, as the thumbnail tools' files are, made a new environment
    on every run; a stable path per converter lets the next run reuse it.
  * Without `--no-config`, uv honours a `.python-version` (and `uv.toml`,
    `pyproject.toml`) in the directories above the scratch directory,
    that is, above the catalog: a script asking for Python ≥ 3.12 ran on
    3.10 that way, under `uv sync` as under `uv run`. The managed tree is
    never consulted: each program's working directory is a scratch
    directory under `<catalog>/tmp/`, and only the interpreter gets the
    file, as descriptor 3.
  * The configuration's canonical text is the only argument; a fixed hash
    seed and UTF-8 output make the output depend on the bytes alone where
    Python would otherwise vary it; no script directory on `sys.path`.
  * **Only the script's own environment.** `uv python find --script`
    names the script environment's interpreter only while that
    environment exists; otherwise it names a base interpreter, or an
    active virtual environment's (with `UV_NO_CACHE`, `uv sync` builds the
    environment in a temporary cache and deletes it, and the converter
    ran on `/usr/bin/python3` without its dependencies). So the
    interpreter must be `<env>/bin/python` beside a `<env>/pyvenv.cfg`
    whose `prompt` is the script's file name, which uv writes into a
    script's environment; any other is `extractor_failed`, naming the
    step and the interpreter, with its `extractor_failures` row, and the
    converter does not run. `UV_NO_CACHE` is therefore not supported.

  One deadline, `Settings::converter_deadline` (120 s), covers the three,
  uv resolving and installing dependencies included; the first run of a
  script needs network access, later ones find the environment in uv's
  cache (preparing it again then takes about 30 ms). uv's own environment
  variables (`UV_CACHE_DIR`, …) apply. Standard output is capped at the
  manifest limit and judged by the `jsonl` rules. A missing uv
  (`extractor_tool_missing`), a timeout (`extractor_timeout`, naming the
  step that was running), an exit status other than 0 of any step
  (`extractor_failed`, naming the step and quoting the last 1,000 bytes
  of its standard error, as for an unsatisfiable dependency or no
  network), or output that breaks the rules gives a diagnostic and an
  `extractor_failures` row naming the converter, and the content result
  stands. `examples/converters/ia_files.py` is the documented example: an
  Archive.org `_files.xml` as one record per `<file>`, validated by
  pydantic models, with its dependencies and its Python version pinned
  (version 2 in the documents; version 1 did not pin Python); DESIGN.md
  §12.4 shows it.
* **Admission** (§9.3, §12.1). In the read's savepoint, with the content
  result, whatever the location check found and whether or not the scan
  is published; never from a sample match, a size comparison, or an
  unstable or failed read. One manifest per Blob and identity, inserted
  with all of its records, 100 to a statement. **Sameness:** a manifest
  keeps `records_hash`, BLAKE3 over each record's text without the
  whitespace outside its strings, followed by a newline. A rendering with
  the same hash inserts nothing; another is an `extractor_output_conflict`
  that keeps the first, as in 1.10. The stored records are not read back
  to compare. The hash is of derived data, kept in the catalog and out of
  every response. A converter's manifest is never recomputed while it
  exists, so tests reach its conflict by turning off
  `Settings::skip_existing`; a built-in renders again on every Verify
  that asks, so a conflict there would mean that the rendering changed
  without a new version.
* **Rebuild.** Manifests are evidence owned by their scan, like derived
  metadata: `filestore rebuild` neither deletes nor recomputes them, and
  the snapshot that compares projections leaves them out.
* **Reading.** `manifest::list` (every manifest, a Blob's, or that of the
  content of the current file at a path, verified or plausible),
  `manifest::detail`, and `manifest::records`: pages of at most 1,000 by
  ordinal, filtered by a JSON path that must exist (a JSON `null`
  counts), optionally equal to a JSON value of the same type (integers
  compared as their text, so exactly at any size, where SQLite's own
  comparison would take integers beyond 64 bits as floating point; reals
  as floating point), and by a substring of the record's minified text. Blob detail and the location
  view list their content's manifests. Records are not indexed by path;
  a filter reads every record of the manifest. A page gives each record
  the current links that name it (its first 100, by statement and line,
  with the current paths of each link's Blob), and the links to the
  manifest as a whole, so that a view of a page of records needs one
  request, not one per record; a line names a record by `record`, or in
  a manifest of one record by `entry` alone. With `select`, a JSON path,
  a page gives instead the element at that path of each record (and
  whether there is one): what the UI's *Link files…* reads of every
  record, evaluated by SQLite as statements and filters are, so that the
  browser needs no second implementation of SQLite's path syntax.
  `GET /api/link-statements?manifest=` lists the statements that name a
  manifest, and a scan's view the manifests its reads made. The list of
  manifests comes in pages, with the total, filtered by text in a
  current path or the rendering (`manifest::page`); a path filter, here
  as in the path search and the Blob list, compares the path as the UI
  shows it, `/` first and names in the text form (`query::path_needles`): it had been cut at
  the newest 2,000 without saying so, and filtered in the browser, so an
  older manifest could not be found.
* **Privacy.** A manifest's records are a copy of the file, checksums it
  lists included (an Archive.org file list has MD5 and SHA-1 values);
  that is file content, which §12.1 puts inside the catalog, not a
  catalog digest. Converters receive the file and their configuration,
  never a path, a name, or a Blob ID; the content digest only selects
  the Blob whose manifest is looked for.
* **Omitted:** retracting a manifest or a run, removing a converter,
  indexes on JSON paths, running a converter outside a scan, and an
  advisor that proposes making files manifests (every `*.info.json`
  beside a video, say): a file becomes a manifest only because a user
  asks.

**Impact.** A Verify can turn any file into queryable records, with the
same evidence rules as any extractor output, and statements can then say
which records describe which Blobs. A converter's first run downloads its
dependencies; a host without network access can still run converters
whose environment is cached, and the built-in extractors.

---

## 2. Situations the proposal does not cover

### 2.1 Scan lifecycle

| Situation | Behavior | Impact |
| --- | --- | --- |
| User cancels a running scan | The scanner stops before the next attempt. It records a `cancelled` gap and publishes what it completed as `finished_with_gaps`. | Long Verify runs can be stopped without losing finished work. Cancellation waits for the **current file's read** to finish: a single 100 GiB file cannot be interrupted mid-read. A program an extractor or converter is running for it is stopped within about a second (1.10). |
| Server receives Ctrl-C or SIGTERM | From then on the worker begins nothing: a request it has not begun gets 409 ("the server is stopping"), with nothing done, and a queued scan stays queued. The running scan is cancelled; the server waits up to 30 s for it to finalize, then exits. | A clean stop publishes partial work. If the current file's read takes longer than 30 s, the process exits and the next start records the scan as *abandoned*. A running extractor or converter does not hold the stop up, and no scan that was waiting starts. A request refused this way recorded nothing, so a retry after the restart, with its `request_id` or not, makes one scan. |
| A worker job panics | The panic is caught; any open batch is rolled back; a running scan is closed as `failed` (unpublished); the worker continues. | One bad file cannot take the server down or leave a scan `running` forever. |
| Requests submitted while a scan runs | The HTTP request waits until the worker reaches it (after the running scan), then the new scan runs. | Queuing several scans from the UI works, but each request appears to hang until the previous scan finishes. |
| Queued scans at shutdown | Kept, not started, and re-enqueued at the next start. | A restart does not lose requested work. |
| Root replaced or unmounted *during* a scan | Detected before publishing (root re-opened and compared); the scan fails unpublished. Admitted Blobs stay (§9.3). | Matches §9.2. A replace-and-restore within one scan (ABA) is not detected. |

### 2.2 Filesystem behavior

| Situation | Behavior | Impact |
| --- | --- | --- |
| Bind mounts from the same filesystem (same `st_dev`) | Entries are measured with `statx`; `STATX_ATTR_MOUNT_ROOT` marks them as boundaries. | Recorded as a boundary, not entered, and no repeated listing failures. |
| `openat2` returns `EAGAIN` (concurrent rename during constrained lookup) | Retried up to 3 times, then reported as an error. | Rare transient failures do not become gaps. |
| Timestamps beyond the years 1677–2262 | Nanosecond conversion saturates. | No overflow or panic. Such timestamps compare equal to each other once clamped, so changes between two out-of-range times go unnoticed. |
| A file grows while it is read | Reading stops once past the opened size; the read is *unstable* and retried once. | Files being written (downloads, logs) produce an `unstable` gap instead of a wrong Blob. |
| A FIFO, socket, or device raced into a file's place | Files are opened with `O_NONBLOCK`; the handle's type is checked; the result is `not_regular`. | No hang, and nothing is read from special files. |
| Duplicate names within one `getdents` listing | The listing is `incomplete` (retried once if stable). | A racing directory never yields false absence. |
| An entry's `statx` fails but the name was listed | The entry is recorded with its error; the listing stays complete. | Name coverage survives per-entry failures. |
| Unreadable directory | The listing attempt fails (`open failed: EACCES`); the earlier listing stays as last-known with a listing issue; its children are not visited. | Shown as a failed listing, never as empty. |
| A listed directory that cannot be confirmed at its path afterwards | Its entries are not processed (gap `descendants_skipped`). | Work is never anchored to an object no longer known to be at that path. |
| A symlink or file where a target's ancestor directory should be | Resolution fails at that component (`target_unresolved` gap, with the anchor observation of what is there). | Targets never follow symlinks; the failed component is reported. |
| Hard links | Each path is its own occurrence, and each must be verified separately. The detail pane lists other paths with the same inode as "not proof". | Matches the proposal (§3.2); a Verify of one link does not verify the other. |
| Empty files and identical copies | All share one Blob each: every empty file is the same Blob. | Tags attach to content: tagging one empty file tags all of them. Intended by the design, but surprising in practice. |
| Reading updates atime | Not compared; reads never change mtime or ctime. | Scans cause no self-inflicted *modified?* states. `O_NOATIME` is not used, because it requires file ownership. |

### 2.3 Evidence edge cases

| Situation | Behavior | Impact |
| --- | --- | --- |
| Which later evidence resolves an earlier failure? | A full recognition resolves everything. A confirmed sample or size comparison resolves `open_failed`, `unstable`, and `location_*` issues. `no_baseline` resolves only `open_failed` and `location_*`. A mid-read I/O error (`unreadable`) stays until a full read succeeds, because samples can miss the failing region. | Restoring permissions and running Check clears the earlier access error; a bad sector is not hidden by a lucky sample. Covered in `tests/regressions.rs`. |
| Integrity errors (digest match with a different size, or a baseline conflict) | The scan fails unpublished, with an error diagnostic. | Integrity problems show in the Scans tab, not as a file status, because the failed scan's evidence never becomes current. |
| A file whose size crosses 1 MiB | Check compares sizes first, giving `size_mismatch` without reading. | The file shows *changed*, and Verify follows; no baseline gap. |
| Content ruled out, then restored with a **new** inode | Compared with the path's last verified content and can become *plausible* again. | Undo-by-replace is recognized. |
| Content ruled out, then edited back **in place** | A file over 1 MiB: `no_baseline` with "ruled out; Verify", or a size mismatch if its size differs from the ruled-out content's. A file up to 1 MiB is read in full by the next Check. | Only a full read re-establishes it, as §7.3 requires. |
| Directory renamed | A recursive Inventory lists the new name fully. Its files are new unidentified occurrences, each suggested as a possible move; nothing is transferred. | One Verify suggestion recovers all Blob IDs. |
| Previous-epoch occurrences | Shown as history (`previous epoch`), never as current. Blob detail lists them among locations. | After adoption the old tree stays browsable as history. |

### 2.4 Operational details

| Situation | Behavior | Impact |
| --- | --- | --- |
| Root configured through a symlink | `init` canonicalizes it; the catalog stores the resolved directory, relative to the catalog directory. | Re-pointing the symlink later does not change the catalog's root. |
| Catalog inside the root, or the root inside the catalog | Rejected at `init`. | Catalog files are never scanned as archive content. |
| Who can read the catalog | `init` creates the catalog directory with mode 0700; thumbnails under `artifacts/`, the temporary files of thumbnail tools and converters under `tmp/`, and the converter scripts `uv` runs under `converters/` are inside it. Opening a catalog whose directory grants any access to group or others prints a warning with the `chmod 700` to run; the catalog still opens, and nothing is changed. | The SQLite files themselves are 0644: only the directory keeps other local users from reading paths, sizes, tags, and digests without the API. |
| Two catalogs on one root | Allowed; each has its own lock. | Read-only scanning means they do not interfere. |
| Non-UTF-8 names in search | Search compares `lower(CAST(path AS TEXT))`. | Invalid bytes match loosely; `lower()` folds ASCII only. Display and storage stay lossless. |
| Very large directories | A listing is held in memory while it is written; the directory view returns at most 20,000 entries. | Fine up to hundreds of thousands of entries per directory; the UI notes truncation. |
| Long tables in the web UI | A view renders every row it holds; none draws only the rows in sight. | A table of about 2,000 rows is comfortable. With 9,000 entries in one directory, opening it, or refreshing it after a catalog change or a scan, blocks the page for 2 to 7 s (headless Chromium), and selecting all takes longer. Polls and a running scan cost nothing extra (3.4). |
| Wall-clock jumps | Ordering uses publication sequence and event order, never time. | Only displayed ages and overdue status are affected. |
| Access to the API | The server binds `127.0.0.1` by default, and every `/api` request must carry the access token as `Authorization: Bearer`. Tools read it from `<catalog>/token` (mode 0600); the web UI takes it from the URL that `serve` prints and keeps it in the browser's localStorage for its origin. No cookie is used, the UI cannot be framed, and `Host` is not checked. | Stops requests from any other origin in the user's browser (other sites, DNS-rebinding host names, pages on other local ports) and any local client that cannot read the token. That is the threat model; against other local accounts the protection is best-effort. The token can be read from the token file, the startup output, the browser's storage for the UI's origin, and the browser's history (the URL first opened). Known limit: the token is stable across restarts and an open tab keeps polling, so a local user who listens on the port while `serve` is stopped receives it, or can serve their own page under that origin on the next visit; deleting `<catalog>/token` rotates it. The catalog directory must be private (see "Who can read the catalog" above). There is no TLS and there are no accounts: do not expose the port. The catalog is as sensitive as the files (§4.1). |

---

## 3. Other design decisions

### 3.1 Architecture

* **Crates.** `crates/filestore` is a synchronous library with no async
  runtime. It holds the catalog, scanner, projection, queries, advisors,
  semantic operations, and command ledger.
  `crates/filestore-server` builds the `filestore` binary: CLI subcommands
  plus the Axum API. The scanner runs on the caller's thread; the server
  calls it from the worker thread.
* **One connection.** All access goes through one `rusqlite::Connection`
  with WAL, `synchronous=NORMAL`, and foreign keys on. Tables are `STRICT`,
  with CHECK constraints for enums and lengths.
* **Nestable atomic sections** (`catalog::atomic`). Implemented with
  savepoints instead of `BEGIN`, so independently atomic operations compose:
  the ledger wraps a semantic operation, and the scanner's 250 ms batch
  wraps per-attempt sections. All code uses `atomic()`, never
  `transaction()`.
* **Shared interpretation.** Status codes are computed once, in
  `query::file_status` and `query::build`, from the projection. The UI never
  derives evidence states on its own. Explanation sentences are composed
  client-side (`web/src/util.ts`) only so that relative ages stay current
  without refetching.

### 3.2 Status vocabulary

| Status | Meaning |
| --- | --- |
| `verified` | Full read with confirmed location; metadata unchanged since. |
| `modified` (shown as *modified?*) | Content was established, but size/mtime/ctime changed since; not proof of a content change. |
| `plausible` | Latest content evidence is a sample match. |
| `changed` | The expected Blob was ruled out at this location. |
| `unidentified` | Never fully read at this occurrence. |
| `listed` / `stale` / `unlisted` / `boundary` | Directory listing coverage. |
| `gone` / `previous_epoch` | History: an ended occurrence, or one from an earlier epoch. |
| `formerly_verified` | In Blob detail: a location that once held this Blob but now holds something else. |

A failure overlays any status as an issue (a red "!" in the UI). It does
not replace the status, so last-known evidence stays visible.

The UI explains a status from the entry alone (`web/src/util.ts`,
`explain`). An entry's `check` is its latest comparison, which since
requested and bundle comparisons (1.9) can be about another Blob than
the one its status is about, or a comparison with that Blob that was not
made again because it is ruled out. So a *changed* file is said to have
had its Blob ruled out at `content_at` "by a size comparison" or "by a
sample comparison" only when `check` is a size or sample mismatch with
that Blob: such a mismatch refreshes a *changed* file's evidence (1.9,
row 7), so then, and only then, `check` is the comparison behind it.
Otherwise the explanation says "a comparison", and describes the later
check apart: not compared again, or compared with another Blob, which
lifts nothing. A *verified* file's later check with another Blob is
likewise said to be about that Blob. The view has what this needs; no
field was added.

### 3.3 API conventions

* JSON over HTTP under `/api`, with paths in the lossless text form and
  content named only by public Blob IDs. [API.md](API.md) documents every
  route. The one route that answers with something else is
  `GET /api/blobs/{id}/artifacts/{name}`, which returns a thumbnail; its
  name stands for one extractor identity, so it is cached as immutable.
* **Access token.** `serve` creates 256 random bits from the OS, as hex, in
  `<catalog>/token` (mode 0600, written through a temporary file) on first
  start and reuses them afterwards; the other subcommands never touch it.
  An existing file that is a symlink, is not a regular file, or grants any
  access to group or others makes `serve` refuse to start; it is not
  repaired, because the token may already have been read. `serve` prints
  `http://<listen>/#token=<token>`: the fragment never reaches the server,
  so the token stays out of request lines and `Referer`. The only
  credential is `Authorization: Bearer <token>`, compared in constant
  time; every `/api` request without it gets 401, and static files need
  none. There is deliberately no cookie: browsers send a cookie to every
  port of its host and attach it to requests that pages of other sites
  make, so it would reach other local servers and let pages on other
  ports act on the API. The threat model is other origins in the user's
  own browser; against other local accounts the protection is
  best-effort, and 2.4 lists where the token can be read and the known
  limit of a stable token.
* **Errors.** Every non-2xx response under `/api` has the body
  `{"error": "<message>"}` and `content-type: application/json`; the one
  extension is a rejected link statement's 400, which adds `failures` and `failures_total`
  (1.17). Handler errors map `Invalid` and `Rejected` → 400, `NotFound` → 404, `Conflict` → 409
  (including stale suggestions and reused request IDs), everything else →
  500. Input that Axum's extractors reject keeps Axum's message: a body,
  query string, or path parameter that cannot be parsed or has the wrong
  type → 400 (Axum's own 422 included), a missing or non-JSON content type
  → 415, a body over 2 MiB (8 MiB for a converter, 64 MiB for a link
  statement) → 413. An unknown route → 404, a method the
  route does not take → 405 with `Allow`, a missing token → 401.
* `GET /api/status` returns progress, the queue, catalog info, and a
  `data_version` that increments on every change. Clients poll it and
  refetch views when the version changes.
* Scan summaries are JSON in `scans.summary`: counts, gaps by code, target
  results, and the cancellation flag.

### 3.4 Web UI

* **Stack.** React and TypeScript with no component library; the CSS is
  hand-written for density (13 px, compact tables, sticky headers).
* **Serving.** A release build embeds `web/dist` in the binary
  (`rust-embed`, `crates/filestore-server/src/web.rs`), so the binary needs
  no source tree; `build.rs` fails a release build when `web/dist` is
  missing. A debug build reads `web/dist` at run time and serves only the
  API while it is missing. `serve --web DIR` serves the UI from `DIR`
  instead. Any path outside `/api` that names no file gets `index.html`.
  Every UI response carries `Content-Security-Policy: frame-ancestors
  'none'` and `X-Frame-Options: DENY`: the UI acts with the token stored
  for its origin, and a page on another local port is the same site, so
  it could otherwise frame the UI and lure clicks into it.
* **Navigation state** lives in the URL hash, so reloads and back/forward
  work.
* **Polling.** The status, polled every 1.5 s (0.4 s during a scan), is
  a context of its own (`useStatus`), read by small components only: the
  root path, the status area, the busy bar, the banners, the toasts, and
  the settings page. The running scan and the latest publication are
  another (`useScan`), read by what shows them: the Scans tab, the
  waiting messages, the thumbnails' pause, the Bundles tab. The frame
  that holds the views (`Shell`) reads neither, and what the views share
  (`useApp`) changes only with the navigation, the settings, and the data
  version as of the last status taken while no scan ran. So a poll that
  changed nothing renders no view, a scan's start renders none, a
  progress poll renders the busy bar alone, and a view renders again
  when the data it shows can have changed. (A first split left `Shell`
  reading the status for the root path and the toasts, so every poll
  still rendered the whole visible view: 1.8 s of script in 10 s idle in
  Browse with 2,100 entries, and the page frozen with 9,000; and the
  running scan in `useApp` rendered every view at each scan's start, a
  frame of up to 4 s with 9,000 entries. Now: 0.03 s idle and 0.12 s
  during a scan with 2,100 entries, 0.1 s and 0.3 s with 9,000.) All
  relative times share one timer, and one renders again only when its
  text changes. The tables' scroll box has paint containment: without
  it, the busy bar's turning spinner cost Chromium frames of 50 to
  130 ms of style, layout and paint over 9,000 rows, several a second.
  `useApi` refetches when its inputs change or when
  `data_version` changes while no scan is running. It gives only data
  fetched for its current inputs: while the request for new inputs
  loads, a view shows that it is loading, not what it had for the
  previous ones. (A dialog that kept the previous base directory's
  files while the new base's loaded, during a scan for as long as the
  scan ran, submitted a bundle of the wrong files.) Data for the same
  inputs stays on screen while it is fetched again. The path search
  shows only its latest answer.
* **Mouse-driven.**
  * Click selects a row for the detail pane; double-click opens a
    directory.
  * Checkboxes select rows, and shift-click selects a range.
  * A selection bar offers Inventory, Verify, Check, Tag, and Add to
    Lineage.
  * Beside every Verify button (the directory toolbar, the selection bar,
    the detail pane) a "with thumbnails" checkbox, one setting that the
    browser remembers, makes the Verify name the `thumbnail` extractor.
    Inventory and Check never name extractors. The Scans tab shows what a
    request named.
  * Status chips filter the table; column headers sort it.
  * Tag and Lineage actions are disabled with an explanation unless every
    selected file is verified.
* **Access token.** On load, and when the fragment changes, the UI takes
  `token` from the URL fragment and removes it from the address bar with
  `history.replaceState`, keeping the navigation state. It tries the token
  with `GET /api/status` and keeps it in `localStorage` (per origin, port
  included) only if the server accepts it, so a link to
  `/#token=<anything>` cannot replace a working token. Every request sends
  the stored token as a bearer header, so a plain `<img src="/api/…">`
  cannot authenticate. When the API answers 401, or the stored token
  cannot be put in a header, the UI replaces every view with one message:
  open the URL that `filestore serve` printed. It keeps polling
  `/api/status`; opening that URL, also in a tab that shows the message,
  recovers.
* **Submitting.** Every dialog that submits does it once at a time
  (`usePending`): its button is disabled while the request is pending,
  and a second click meanwhile does nothing.
* **Busy state.** A progress bar with a Cancel button while a scan runs.
  Detail requests made during a scan show "waiting for scan #N to release
  the catalog" instead of failing. Every read a view no longer needs (its
  inputs changed, or the view is gone) is aborted (`AbortController` in
  `useApi`, the values *Link files…* reads, the path search, the Lineage
  dialog's lookup), which frees its connection; an aborted read is never
  shown as an error, and a mutation is never aborted. A browser keeps six
  connections to a server, and every request but the status poll and
  Cancel waits for the worker behind a scan: at most four such requests
  are sent at a time (`api.ts`), the rest wait in the page, so that the
  poll and Cancel always find a connection. (Seven selections during a
  scan used to take every connection: the busy bar froze, and Cancel,
  clicked 4 s into a 20 s scan, reached the server when the scan had
  succeeded; now it stops the scan at once.) The server does not run a
  read whose client went away before the worker reached it (`Handle::read`):
  30 such reads abandoned behind a scan held up the next request for
  5.3 s after the scan, and now for none.
* **Thumbnails** (`web/src/thumbs.tsx`). The Browse detail pane and the
  Blob panel show the thumbnail that a view names. An `<img src>` cannot
  send the token, so each artifact is fetched through the API client and
  shown from an object URL: one per artifact, shared by every image that
  shows it, and revoked a few seconds after the last of them is gone.
  Artifacts never change under one name, so nothing else invalidates it.
  A 404 (a lost file) shows nothing, and is tried again when the catalog
  changes. The browser's own cache may still hold a lost file it fetched
  before (the route marks artifacts `immutable`) and show it: the bytes
  are those a Verify would make again. At most three load at a time, and none starts while a scan
  runs: the artifact route waits for the worker like every view, and
  waiting requests would hold the browser's few connections to the
  server, which the status poll needs. Browse has an optional thumbnail
  column, off unless the browser remembers it on; its images load only
  for the rows on screen (an `IntersectionObserver`) and are let go when
  their rows scroll away, so a directory of 20,000 images holds only what
  is shown.
* **Declaring a bundle** (`web/src/bundleDialogs.tsx`). *Declare
  bundle…*, on the directory shown in Browse and on a directory in the
  detail pane, asks `GET /api/files` for every file below it and says how
  many the bundle will hold and how many would not resolve, by reason,
  with the paths; also the directories below whose contents are not
  established, and the entries that are not regular files. While any
  file would not resolve, it offers a Verify of the directory (unlimited
  depth) and does not submit; the list follows the catalog, so it shows
  the result once the Verify is published. A directory below that is
  unlisted or stale is a warning, not a refusal: its files are unknown to
  the catalog and will not be part of the bundle (if they appear later,
  a check reports them as added); the dialog offers a Verify when one
  could list it (unless access to it was denied, `EACCES` or `EPERM`;
  an unstable or incomplete listing is listed again) and declares
  without them through a button that says so. When current bundles are
  declared at the directory, it names them (it does not declare until
  the list of statements has loaded, and shows that request's error);
  with exactly one, it offers to replace it (checked by default), which sends `replaces`, and otherwise
  says that it declares alongside. It submits a statement with
  `bundle: true`, the directory as `base`, and one `path` line per file,
  as a `Blob` built from one part per line. The UI names itself as the
  submitter: `filestore-web`, the version of `web/package.json`, and the
  configuration "declare a directory: every current file below base, by
  path". The server decides: a rejection (evidence changed since the
  list) shows the failing lines from `failures`, with the same remedy.
  More than 100,000 files is more than the route lists, and the dialog
  refers to `filestore link`.
* **Bundles tab** (`web/src/Bundles.tsx`). A bundle has no name: it is
  shown by its base paths, the short form of its statement ID, and its
  submitter. The list gives each current bundle its bases (where it was
  declared and where it was checked), its number of files, submitter,
  age, and the latest check at each base: state, age, and "changed
  since" when `newer_evidence` is set; "not checked" at a
  declared base never checked. A toggle adds withdrawn and superseded
  statements, and dismissed bases. The tab counts the current bundles that are damaged where
  last checked, and the list says so in a banner: no scan repairs them,
  so no advisor proposes one. Selecting a bundle shows its lines (path,
  Blob, role, and the files at its bases that hold the Blob), and per
  base the latest check's report: every path's outcome and reason, those
  not matching first, the added files, structural differences, and the
  directories not listed. Actions: Check and Verify at each base,
  *Check at…* a directory picked from a tree (how a moved bundle is
  checked), *Dismiss…* a damaged or unresolved check at a base (1.17),
  whose confirmation says that the check stays in history and that
  checking there again shows the base again, and Withdraw, whose confirmation says that the
  statement stays in history. A dismissed base is not counted as
  damaged, not marked in Browse, and not listed; the history toggle
  ("show history: withdrawn and superseded bundles, dismissed checks")
  lists it, marked dismissed, with *Undo dismissal*. Bundle scans never
  name extractors.
* **Bundles elsewhere.** Browse marks a directory where a current bundle
  was declared or checked, in its summary and in its row of the parent's
  table, with the latest state there ("not checked" without a check). The
  file detail pane lists the links of the file's Blob, those of a bundle
  that occurs at the file's location first, with that bundle's base and
  state, or "not checked" where it applies on the declaration alone; dimmed,
  like tags, unless the file is verified. Browse's *Last check* column
  shows a comparison with another Blob than the file's own (a bundle's or
  a request's) muted, as "other Blob", with which one and the result in
  its tooltip: a size mismatch with another Blob says nothing against a
  verified file. The Blob panel lists the Blob's current links by
  statement. Scans show the bundle a scan names and the
  state it found. History renders the summaries of link statement
  operations from their recorded change (the bundle, its files and base,
  and the submitter), and shortens statement and Blob IDs in every
  summary to links.
* **Thumbnail override.** The Blob panel's Thumbnail card offers "Use
  another Blob's thumbnail…" and "Clear". The dialog takes the Blob of a
  verified file found by the path search that adding a revision uses
  (`PathPicker`, which here shows each file's own thumbnail), or a pasted
  Blob ID; a refusal, such as Q18's for a Blob without a thumbnail, shows
  the server's message with its remedy. The detail pane and the Blob
  panel say from which Blob an overriding thumbnail comes, and History
  lists both operations like the others.

* **Treating files as manifests** (`web/src/manifestDialogs.tsx`).
  *Treat as manifest…*, in the Browse detail pane for a file and in the
  selection bar for a selection of present files, chooses `json`,
  `jsonl`, or a registered converter (by name, the newest version first)
  and, for a converter, a configuration: JSON object text, checked in the
  browser before it is sent. It submits one Verify with a file target per
  file, naming the rendering, and opens the scan. A selection too large
  for one request (the server takes 2 MiB of JSON, about 10,000 long
  names) is refused in the dialog, which says how many such files one
  request takes; it is not split into several scans behind the user's
  back. The scan's view lists
  the renderings asked for, the manifests made, and each rendering that
  made none with its diagnostic, the converter's last lines of standard
  error in monospace. A scan that made nothing and failed nothing says
  that the content may have had its manifests already: a rendering
  stores nothing new, and the scan has no record of it.
* **Manifests tab** (`web/src/Manifests.tsx`). A narrow list of
  manifests, newest first, 500 to a page, filtered on the server by a
  current path or the rendering, with how many match: a current path of
  the file in full (two `list.jsonl` in different directories differ)
  or the Blob, the rendering (a converter marked ⚙ and linked to its script),
  a configuration other than `{}`, records, and age; and the selected
  manifest beside it. Its view gives the statements that name it (with
  their lines on demand and *withdraw…*), the files linked to the
  manifest as a whole, and its records: 100 to a page, each on one line
  cut at 240 characters, a click away from being pretty-printed (cut at
  256 KiB), with the files or Blobs linked to it beneath, all from one
  request per page. Each value's text is written once, and only as far
  as it is shown (`jsonTextUpTo`), and a record's row renders again only
  when the record or its state changes: with a record of 29 MB on screen
  the tab spends no time in long tasks while idle, where writing the
  whole record on every status poll had kept it busy 10 s in 10. A page
  of records is fetched when it is another page; on a catalog change only
  its links are fetched again (`data=false`), since records never change. The filters are the API's; a refused one shows the
  server's message beside the fields and no stale page. The address can
  name a record (its page opens with it shown) and a statement. The
  Converters section lists converters and shows a script read-only, in
  monospace with line numbers (a CSS counter, so copying takes the code
  only), and registers one from pasted text or a chosen file; a 409 says
  to choose a new version when that name and version are registered (the
  dialog asks for the converter after the refusal, rather than reading
  the message). A server that is stopping refuses waiting requests with
  a 409 whose message begins "the server is stopping" (API.md); the UI
  tells it by that prefix (`ApiError.stopping`), shows the message,
  which says that nothing was done and to try again after the restart,
  and takes it neither for a conflict nor for a stale suggestion.
* **Linking files to records** (`LinkFilesDialog`). DESIGN.md §12.4's
  last step, in general. A base directory (by default that of the
  manifest's file; the *Check at…* picker changes it) and the JSON path
  at which each record names its file relative to the base (the
  string-valued top-level keys of the records the view shows, or else of
  the first 20, are offered, `$.name` first; any path can be typed). The dialog reads the value at
  the path of every record (`select`, 1,000 a page) and `GET /api/files`
  for the base, and previews: records that name a file that resolves; a
  file that would not (with the reasons, and a Verify of the base offered
  first: nothing is submitted while one would not); no file present; no
  safe relative path (not a string, empty, absolute, an empty, `.`, or
  `..` component, a NUL, or not valid Unicode: such a value is listed,
  never normalized into a path); and the files below the base that no
  record names. A record's string is compared with the files in the
  API's text form (`%` written `%25`). Two records that name one file
  are both linked. Without the bundle box, one statement names the
  manifest with a `path` and `record` line per matched record. With it,
  the statement is a bundle of every file below the base, `record` on the
  lines that matched: a bundle has one line per path, so a file named by
  several records is linked to the first of them there, and the dialog
  says so (a gap in the brief, which asked for both). With exactly one
  current bundle declared at the base that names no manifest, it offers
  to replace it, checked by default; the Declare dialog's rules for
  unlisted directories and for waiting for the bundles declared there
  apply, through the parts the two dialogs share (`bundleDialogs.tsx`).
  The UI is the submitter, its configuration naming the path and whether
  it declared a bundle. A rejection lists the failing lines and keeps Link
  disabled while the preview is the one it was made from; once the file
  list is fetched again, after a scan, the refreshed preview decides, as
  in the Declare dialog. The dialog's other choice, **the manifest as a
  whole describes the files below the base**, is §12.4's statement about
  the item metadata (`crab_meta.xml`), whose lines name no record: every
  file below the base that resolves, on a line without `record`, with
  the same preview of files that would not resolve (nothing is submitted
  while one would not), the same bundle box and replacement offer, and
  the same rules for unlisted directories. The files that hold the
  manifest itself are left out, a reading of §12.4: its record
  "describes every file of the item", and a file linked to the manifest
  it holds says nothing; in a bundle, which lists every file for its
  layout, the manifest's file has a line like the others. *Link a file…*
  on a record submits a one-line statement: a verified file picked by
  path, the record, and optionally an entry and a role; on the manifest
  itself, the same without a record, to the manifest as a whole.
* **What links name, where links show.** The file pane, the Blob panel,
  and a statement's lines in the Bundles tab give each link's manifest,
  record, entry, and value, compact and expandable, or that the value was
  left out, with a link to the record's page. The file pane and Blob
  panel list the content's manifests. The Bundles tab's panel serves a
  statement that is no bundle too (no bases, no checks), and a link to
  such a statement opens it with its manifest in the Manifests tab.
* **JSON values as stored.** Views that carry records or the values
  links name (`exactly` in `api.ts`) are parsed by the UI's own JSON
  parser (`parseExact`): a number JavaScript would change (an integer
  beyond 2^53, `1.50`, `-0`) keeps its text, and an object whose members
  JavaScript would order or merge differently (an integer-like key such
  as `"10"`, which a JavaScript object lists first; a duplicate key, of
  which it keeps the last) keeps them in the order given, duplicates
  included, beside the plain object that other code reads. `jsonText`
  and `JsonValue` show them so: `{"b":1,"10":2,"a":3,"2":4}` and
  `{"a":1,"a":2}` as stored. It is about twice as slow as `JSON.parse`
  (0.9 s for a 28 MB record).
* **Sidecar suggestions.** A `link_statements` suggestion is listed with
  the semantic proposals, with its pairs (sidecar and manifest, the file,
  its Blob) and *Accept: link N files*, which submits them.

### 3.5 Testing approach

* **Real filesystem.** Integration tests run real scans over trees created
  under `.local/test-tmp` (btrfs during development).
  `tests/common/mod.rs` provides the fixture.
* **Rebuild equivalence.** Most scenario tests end with
  `assert_rebuild_matches()`.
* **Regressions.** `tests/regressions.rs` holds the scenarios an
  independent review found: a sample hiding a mid-read failure, root
  replacement mid-scan, timestamp overflow, target normalization, the
  comparison target after replacement, and immutability holes.
* **Known simplifications.** `tests/limitations.rs` pins down the
  simplification described in 1.2.
* **Statements and bundles.** `tests/comparison.rs` covers a requested
  comparison Blob, `tests/report.rs` the expected-tree report outcome by
  outcome, `tests/links.rs` statement validation, path resolution,
  replacement, withdrawal, and immutability, `tests/bundles.rs` bundle
  checks and their states, Q13's and Q14's acceptance cases that need no
  manifest among them, and `tests/bundle_advisor.rs` the bundle advisor
  rule by rule.
* **Manifests and converters.** `tests/manifests.rs` covers manifest
  requests and the built-in `json` and `jsonl` (each strictness rule, the
  limit, an empty file, 30,000 lines, closure, reading and filtering),
  `tests/converters.rs` registration and converters with a shell script
  standing in for `uv` (descriptor 3, the configuration, output
  independent of name and location, failures, the deadline, a missing
  `uv`, skipping, conflicts, a converter named `json`, an unstable read,
  admission whatever the location check finds) and the example converter
  through the real `uv`, skipped, saying so, without it; and
  `tests/manifest_links.rs` statements that name a manifest, rule by
  rule, and the links a page of records gives; `tests/sidecar_advisor.rs`
  the sidecar advisor rule by rule (each name pattern, near misses,
  ambiguity, record counts, unverified files, an existing link,
  withdrawal, acceptance with provenance and convergence, a stale
  acceptance, writing nothing, priority, the evidence cap).
  The tests that run the real `uv`, here and in the server's tests, keep
  their catalogs at fixed paths under `.local/test-tmp/` (`env_named`,
  `scratch_named`): uv keeps a script's environment by the script's path,
  so a new catalog per run would leave a new environment in uv's cache
  every time.
* **Extractors.** `tests/extract.rs` covers extractor selection and the
  thumbnail extractor with shell scripts standing in for its tools (call
  site, stability, skipping, deadline, conflicts, a missing tool, failed
  runs, the sweep). `tests/thumbnails.rs` runs ImageMagick, `pdftoppm`, and
  `ffmpeg` on samples they make, and skips a test, saying so, when its
  tool is missing. `tests/backfill.rs` covers the backfill advisor rule by
  rule, and `tests/overrides.rs` the thumbnail override, both with the
  scripts.
* **Server.** `crates/filestore-server/tests` start the real binary on an
  ephemeral port against a scratch catalog and talk to it over HTTP
  (`ureq`); `tests/common/mod.rs` there starts and stops the servers.
  `auth.rs` covers the access token, `errors.rs` the error shape,
  `routes.rs` the behaviour of single routes, `artifacts.rs` thumbnails
  through the API and the CLI (with ImageMagick: views, the artifact
  route, the backfill suggestion, and the override routes), `bundles.rs`
  statements, bundle checks, links, the files below a directory, and
  the bundle advisor's suggestion through the API and `filestore link`,
  `manifests.rs` manifests, records (with their links, and `select`),
  converters, statements about a manifest, and the sidecar suggestion
  through the API and the CLI (the example converter with the real `uv`
  when it is installed), and `web.rs` serving the UI with `--web`.
* **UI.** The UI was exercised end to end with a headless browser during
  development: inventory, verify, offline changes, Check, acceptance of
  suggestions, Lineage review, tagging, and root adoption; then thumbnails:
  a Verify with thumbnails, the detail pane, the Blob panel, the column
  and its loading of visible rows only, a lost artifact, the backfill
  suggestion, and overrides through the picker; then bundles, on the
  `mirror/crab` item of DESIGN.md §12.4 and a directory of 3,000 small
  files: declaring an unverified directory (refused, Verify offered),
  Verify and declare, Check and Verify at the base, a move and *Check
  at…* the new base, an edit found by a plain Check (newer evidence, the
  advisor's proposal, accepted: damaged, counted on the tab), an added
  file in the report, withdrawal and the history toggle, a stale list
  rejected by the server, and declaring the large directory; after the
  review, a check at the wrong directory dismissed and shown with the
  history toggle, a directory below that cannot be listed (a warning,
  declared without it), and declaring again where a bundle is
  (replacing it); then manifests, on the `mirror/crab` item with its
  real `crab_files.xml`, a directory of sidecars, and a JSON Lines file
  of 3,500 records: registering `examples/converters/ia_files.py` from a
  file and reading its script back, a registration refused with 409,
  *Treat as manifest…* on the file list with the converter and on a
  selection of sidecars with `json`, a configuration refused in the
  browser, a converter that exits with status 3 and its standard error
  in the scan's view, the Manifests tab (paging through 3,500 records,
  each filter, a bad path), *Link files…* with `$.name` with and without
  the bundle box (replacing the bundle declared without a manifest, then
  a check, intact), a file that would not resolve, the links and values
  in the file pane, the Blob panel, and the Bundles tab, a link to its
  record, a file linked by hand (an entry that names nothing rejected),
  the sidecar suggestion accepted and not offered again, and a
  withdrawal that makes it eligible again; after the review, the same
  run against a release build, and: records whose members JavaScript
  would reorder or merge, shown as stored; §12.4's item metadata
  rendered by a converter and linked to the item's files as a whole; a
  list of 2,108 manifests, paged and filtered on the server; a base
  changed in *Link files…* while a scan held the catalog (the dialog
  waits, Link disabled, nothing recorded); and a registration refused
  while the server stopped (no hint of a conflict). The reviewer's
  measurements of a 29 MB record were run again: no long tasks while
  idle, a click answered in 0.1 s. Those scripts are scratch and not
  part of the repository.

---

## 4. Defaults and limits

| Setting | Value | Where |
| --- | --- | --- |
| Sampling policy | 16 blocks × 64 KiB; full read up to 1 MiB | `sample.rs` |
| Retries | 1 after an unstable read or listing; none after an open failure | `scan::RETRY_LIMIT` |
| Write batching | 250 ms; committed before reads of ≥ 8 MiB and before a seeking extractor runs | `scan::BATCH_INTERVAL`, `LARGE_READ` |
| Read buffer | 1 MiB | `scan::READ_BUFFER` |
| `sniff` head | first 8 KiB | `extract.rs` |
| Seeking extractor deadline | 30 s per file, all its programs together; then `SIGTERM`, and `SIGKILL` 1 s later | `extract::DEADLINE`, `extract::GRACE` |
| Thumbnail size | 256 px on the longer side (setting 16–1024) | `thumbnail::DEFAULT_SIZE` |
| Tool output | 16 MiB of PNG at most | `thumbnail.rs` |
| A manifest's bytes | 64 MiB buffered by `json` and `jsonl`, and printed by a converter | `manifest::DEFAULT_LIMIT`, `Settings::manifest_limit` |
| Converter deadline | 120 s per run, `uv` installing dependencies included; then `SIGTERM`, and `SIGKILL` 1 s later | `extract::CONVERTER_DEADLINE` |
| Converter script | 1 MiB; names and versions 1 to 64 characters | `converter::MAX_SCRIPT` |
| uv's configuration for converters | none: no `uv.toml`, `pyproject.toml`, or `.python-version`, the user's own included; the `UV_*` variables of the `filestore` process apply (an index, a proxy, offline mode), but `UV_NO_CACHE` is not supported (every converter fails) | `--no-config` in `converter.rs` |
| A converter's Python and dependencies | not part of its identity; pin them in the script (`requires-python`, `dependencies`) | the script's metadata |
| uv environments of converters | one per catalog and converter version, under `$UV_CACHE_DIR/environments-v2/` (`~/.cache/uv/…`), named after the converter; Filestore never removes them, and removing them is safe | uv |
| Records inserted per statement | 100 | `manifest.rs` |
| A link's value in views | 4 KiB of JSON text; containers over 8 KiB stored are not rendered; per response the first 1,000 links that name a record or an entry, until 256 KiB | `manifest::VALUE_LIMIT`, `VALUES_PER_RESPONSE`, `VALUE_BYTES_PER_RESPONSE` |
| Manifest records | pages of 100 by default, at most 1,000; 100 links listed per record and to the manifest as a whole; 1,000 manifests in a scan's view | `manifest::RECORDS_DEFAULT`, `RECORDS_LIMIT`, `links::RECORD_LINKS_LIMIT`, `manifest::OF_SCAN_LIMIT` |
| The UI's manifest views | pages of 100 records, each line cut at 240 characters, pretty-printed JSON cut at 256 KiB; *Link files…* reads 1,000 values a request | `web/src/Manifests.tsx`, `widgets.tsx`, `manifestDialogs.tsx` |
| Verification horizon | 730 days (setting) | `catalog::DEFAULT_VERIFY_HORIZON_DAYS` |
| Directory view | 20,000 entries | `query::ENTRY_LIMIT` |
| Files below a directory | 100,000 (a request may ask for fewer); 1,000 incomplete directories | `links::FILES_LIMIT`, `INCOMPLETE_LIMIT` |
| A statement's detail; a bundle check's report | not cut: about 190 to 210 bytes a line (5.6 to 6.3 MB for 30,000), and 135 bytes a path (4.1 MB); the UI fetches a report once, and a detail again only when the statement's checks or the latest publication change | `links::detail`, `bundles::check_detail`; `web/src/Bundles.tsx` |
| API lists | 2,000 Blobs, 500 scans, 500 search hits, 500 history entries; manifests in pages of at most 2,000 (the UI's of 500), filtered on the server | `api.rs`; `manifest::LIST_LIMIT` |
| Suggestion evidence | 200 items per suggestion (total count reported) | `advise::EVIDENCE_LIMIT` |
| Lineage proposals | 50 successor, 100 name-sequence; sequences of 2–20 | `advise.rs` |
| Sidecar proposals | 100 directories, each with all its pairs | `advise.rs` |
| Shutdown grace | 30 s for a cancelled scan to finalize | `filestore-server/src/main.rs` |
| Listen address | `127.0.0.1:7878` | CLI flag `--listen` |
| Request body | 2 MiB at most (Axum's default); a converter 8 MiB; a link statement 64 MiB | `axum::extract::DefaultBodyLimit`, `CONVERTER_BODY_LIMIT` and `STATEMENT_BODY_LIMIT` in `filestore-server/src/api.rs` |
| Access token | 256 bits, hex, in `<catalog>/token`; the UI's copy in `localStorage` key `filestore.token` | `filestore-server/src/auth.rs`, `web/src/api.ts` |
| Catalog directory | created with mode 0700; a warning when group or others have access | `catalog.rs`, `filestore-server/src/main.rs` |

## 5. Measured performance

Release build, btrfs on NVMe, files in the page cache unless noted.

| Workload | Result |
| --- | --- |
| Test corpus (2,052 entries, 4.4 GiB): Inventory | 0.17 s |
| … Verify | 6.5 s (about 700 MB/s; BLAKE3 single-threaded) |
| … Check (1,265 full reads ≤ 1 MiB, 777 samples) | 1.6 s |
| … `filestore rebuild` | 0.4 s |
| Synthetic 100,000 small files in 2,000 directories: Inventory | 7 s |
| … Verify | 32 s (about 3,100 files/s, dominated by per-file overhead) |
| … Check | 22 s |
| … rebuild of three scans | 13 s |
| API on the 100k catalog | directory views ~3 ms, tree 120 ms (first, uncached), suggestions ~1 s |

Hashing is single-threaded. A cold disk or a spinning disk sets the pace for
Verify; Check's fixed 16 seeks per large file are its dominant cost on HDDs.

Thumbnails cost a process start or two per file, and the tool's own work.
On a smaller machine (one vCPU, ext4), a thumbnail Verify of seven small
files took 1.06 s for six runs: an image or PDF needs one program, a media
file two (`ffprobe`, then `ffmpeg`). Starting the scan asks the four tools
for their versions. A second such Verify, which found every result in
place, took 3 ms.

Link statements, on the same smaller machine, release build: in a tree of
100,000 small files in 100 directories (Verify 56 s), a statement that
declares them a bundle by path, 100,000 lines (2.7 MB), was accepted by
`filestore link` in 6.9 s, every path resolved from the projection. One
whose 100,000 paths name no file was rejected in 4.8 s, of which reading
and checking the lines took about 0.3 s; through the API it took 5.5 s
and answered 136 KB (the first 1,000 failures and the count, 1.17).

Manifests, release build, on the development machine: a Verify that
renders a JSON Lines file of 100,000 records (10.3 MB) as a manifest took
0.66 s, against 9 ms for the same Verify without the manifest; a second
one, which renders the records again and finds them the same, 0.20 s.
Through the API, a page of 100 records took 16 ms (25 ms at offset
99,900), a filter on a path that must exist 47 ms, on a path equal to a
value 0.16 s, and a substring 0.10 s, each over all 100,000 records. A
statement of 50,000 lines, each naming one of those records and an entry
in it, was accepted in 1.4 s, and its detail, 10 MB with the values of
the first 1,000 lines (1.17), took 0.22 s (0.8 s with every line's
value). Entries of one large record cost more: SQLite finds an array's
Nth element by walking the array, so a statement of 50,000 lines naming
`$.files[N].name` in a `json` document of 50,000 files (2 MB, one record)
took 4.9 s to accept, growing with the square of the number; its detail
takes 0.2 s, since views look up the first 1,000 values only (8 s when
they looked up all). One record per file, as `jsonl` and the example
converter make, avoids the cost of acceptance. A converter's run costs about a
second (uv, Python, pydantic) once its environment is cached.

A bundle of 30,000 files, the whole of a tree of 30,000 small files in
300 directories, release build on the same machine: the list of
statements, which computes `newer_evidence` (1.17) for its one check by
one query over the 30,000 links, answered in 37 to 54 ms, both when
nothing had changed since the check (the query reads every path) and
after a touched file; the location view of one of its files in 37 ms.
The statement's detail took 0.21 s and 5.6 MB, the check's report 0.15 s
and 4.1 MB, and the suggestions 0.23 to 0.33 s.
