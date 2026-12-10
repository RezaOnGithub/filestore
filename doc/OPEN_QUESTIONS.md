# Filestore: Design Questions and Decisions

This file tracks design issues and their resolutions in [DESIGN.md](DESIGN.md).
Work through the numbered issues in order, recording the decision here and
updating the relevant design sections when a decision is made. Directions
explicitly marked proposed are not yet accepted requirements.

Q1 through Q14 are resolved; review reopened Q12 and replaced its registered
schemas with converter scripts. Q15 and Q16 are open. Q17 through Q19 are
resolved; the details Q17 left open were decided for the prototype when
manifests were built. Proposals that are not yet part
of the design, including running an extractor outside a scan, are in
[IDEAS.md](IDEAS.md). Root replacement and rebinding must support backups
restored off the original host. The catalog's logical archive and Blob
identities must survive a change of host, filesystem, path, or inode numbers
when the catalog is preserved.

The three scan operations are **Inventory** (names, hierarchy, and metadata),
**Verify** (exact Blob identity), and **Check** (sampled fingerprint comparison,
with Verify when the rounded plan covers the whole file). Operation, scope, and
run outcome are independent. Each can cover selected files, a directory, or the
root. Outcomes are `succeeded`, `finished_with_gaps`, `failed`, and `abandoned`.
A limited scope is not a gap. **Check** replaces "quick scan"; reserve **full
read** for reading one file's entire contents and avoid "full scan" and "partial
scan". **Directory instance** replaces "directory incarnation"; continuity
remains a qualified interpretation.

The model's four nouns are **Blob** (which bytes), **Location** (where),
**Observation** (what one scan saw), and **Occurrence** (a Blob at a Location as
far as the evidence shows). "File" means only the object on disk. **Content
digest** replaces "Match ID". **Advisor** replaces "analyzer"; **extractor** and
**derived metadata** replace "Blob analysis". A **manifest** is a file whose
content a built-in JSON extractor or a registered **converter** script has
rendered as JSON records. A **link statement** asserts about a set of Blobs
that a manifest describes them, that they form a **bundle**, or both. A bundle
fixes the files' relative layout, with or without a manifest. A **thumbnail
override** shows another Blob's thumbnail for a Blob.

## Q1. Root replacement, filesystem context, and epoch ordering

**Status:** Resolved; decision incorporated into DESIGN.md.

**References:**
[Root bindings, comparison, and adoption](DESIGN.md#33-bindings-identity-epochs-and-restores),
[root configuration schema](DESIGN.md#131-root-configuration-and-scanning).

**Issue:** The observed root identity was part of the context used to decide
whether comparison was permitted. A changed root could start a new epoch before
replacement was checked, turning detectable replacement into incomparable
identity. The restore workflow also needed a way to assess a new filesystem
context without demanding that native identifiers survive an off-host backup.

**Decision:** Offer adoption of the newly observed filesystem identities after
Check against a fixed reference view. Separate the filesystem comparison context
from the root object. Where the context is comparable, check root replacement
before resetting epochs. Where it is not, continuity is unresolved. Neither case
automatically activates a new binding.

The agreed workflow is:

1. Record a candidate binding and fresh native observations. Freeze the catalog
   reference by binding, epoch, publication boundary, interpretation version,
   and scope.
2. Compare candidate and reference by root-relative location, entry type, and
   Check results. Inode differences are not discrepancies.
3. Classify expected files as verified match, sample match, changed, missing, or
   unresolved. Count added file locations separately, and retain directory and
   other structural differences.
4. Calculate the exception budget and present the counts and their evidence:

   ```text
   exceptions = changed + missing + unresolved + added
   compared_locations = expected_file_locations + added_file_locations
   exception_rate = exceptions / compared_locations
   ```

5. Offer the initial low-discrepancy recommendation with complete namespace
   coverage, at most 1% exceptions, and at most 20 exceptions. Unknown reference
   areas or incomplete candidate coverage cannot support a whole-root
   recommendation. With no useful expected files, the score is insufficient
   evidence rather than perfect agreement.
6. Show exceptions by top-level directory, affected expected bytes, and distinct
   matched Blobs, separating full recognition from sample agreement. An entirely
   missing top-level subtree or significant type change needs explicit review
   even if the aggregate score is small.
7. On acceptance, activate the candidate binding and record the reference,
   comparison, thresholds, exceptions, and reviewed limitations atomically.
   Recheck the candidate root/context and the previous active binding before
   activation. Changed relevant evidence needs fresh review.

The thresholds are configurable recommendation defaults, not confidence bounds.
The user can explicitly adopt outside them or with unresolved scope after
review. A report with 18 exceptions among 10,006 locations is approximately
0.18% and qualifies when coverage is complete and structural differences are
reviewed.

A candidate scan is published only in its own binding until adoption. Activation
preserves its fresh identity epoch and the original evidence times and
strengths. Sample matches do not become location verification, old inode
identities are not rewritten or declared equivalent, and unscanned coverage is
not inherited.

**Implementation consequence:** The active binding is selected by an immutable
activation record rather than the latest binding row. This permits candidate
scanning without silently changing the active archive view. Activation can also
be the durable result referenced by accepted-action provenance.

**Acceptance cases:** Restore onto another host, detect a local replacement
before changing epochs, retain the active view during candidate scanning,
include unresolved files in the exception budget, expose concentrated structural
differences, reject stale activation preconditions, and retain explicit adoption
with unresolved scope. A missing root remains a failure rather than an empty
candidate. Full recognition continues to recover existing Blob IDs independently
of inode changes.

## Q2. Attribution of a read to the object actually opened

**Status:** Resolved; decision incorporated into DESIGN.md.

**References:** [Read procedure](DESIGN.md#34-open-handles-and-scan-stability),
[measurement ownership](DESIGN.md#35-attributing-measurements-to-the-opened-object),
[file-read schema](DESIGN.md#133-file-reads-blobs-and-baselines).

**Issue:** Enumeration sees `/report.pdf` at inode 100. Another program replaces
it, and the scanner then opens inode 200, reads it stably, and confirms its
location. The read is useful, but none of inode 200's properties may be
attributed to the earlier inode-100 sighting.

**Decision:** Distinguish the **trigger observation** that prompted the work
from the **opened observation** measured directly from the handle. Every
successful file open for a read creates a fresh opened observation, including
when its native identity agrees with the trigger. This preserves the earlier
snapshot through in-place edits as well as replacements.

The original sighting remains immutable, including unknown fields. Newly
measured size, timestamps, recognized Blob, sample results, byte counts, and
location outcomes belong only to the opened object and its read attempt. The
trigger link records provenance; it cannot transfer any of those properties.

Compare native identities only in a comparable context. A changed identity
requires fresh observations and re-resolution of affected ancestor anchors.
Unavailable comparison leaves continuity unresolved. Neither prevents retaining
valid content recognition; location verification still needs its own checks. An
old Blob may remain an explicit sampling comparison target without asserting
continuity with its former occurrence.

Do not insert the opened observation into the earlier enumeration or rewrite its
entries. Apply the same ownership rule to directory opens and listing attempts.
Open failures retain their diagnostic and any trigger without inventing an
opened object or content evidence. Failure before any observation is recorded as
a target failure.

**Implementation consequence:** File-read attempts have separate
`trigger_observation_id` and `opened_observation_id` references. Directory
enumeration attempts likewise distinguish their trigger from the freshly opened
directory. Insert immutable attempts after resolving the open, with those
references fixed. Selected results refer to attempts and obtain any measured
object association through the opened reference. A valid read of inode 200 need
not be discarded or require a rescan of unrelated siblings.

**Acceptance cases:** Replacement between listing and opening retains both
sightings and attributes no property of inode 200 to inode 100. Unknown fields
in the original stay unknown. Matching identity after an in-place edit also
leaves the earlier snapshot unchanged. A failed open creates no fictitious
object. New observations never change membership of an earlier listing.

## Q3. Evidence ordering and per-location transitions

**Status:** Resolved; decision incorporated into DESIGN.md.

**References:**
[Scan operations](DESIGN.md#51-operation-and-scope-are-independent),
[transition rules](DESIGN.md#73-projection-rules),
[exclusive scans](DESIGN.md#91-one-scanner-explicit-attempts),
[freshness policy](DESIGN.md#64-verification-freshness-is-a-maintenance-policy).

**Issue:** "Latest usable" evidence was underspecified when a location had
metadata observations, verifications, fingerprint checks, and failed attempts
from different times. Selecting only successful results could hide later
contradictions, while merely displaying the latest scan would lose earlier
information outside its scope.

**Decision:** Reduce read load through three operations and ordinary ordered
state transitions. Continuous file tracking is not a prerequisite. Preserve
uncertainty and offer Verify when exact identity is needed. Tags and revisions
retain their established Blob references independently of uncertain placement.

A scan takes exclusive application access to the database. Other scans, readers,
advisor queries, and semantic operations wait. The prototype also executes
filesystem attempts sequentially, including retries, so scan sequence and
within-scan event order suffice. External filesystem changes remain possible;
keep handle stability checks, location checks, and Q2's measurement ownership.

Each location's derived summary retains the latest metadata, latest content
assessment, last eligible verification, fingerprint comparison target/result,
and location outcome. Directory listing coverage has its own time and scope.
Apply these rules:

- Inventory refreshes structure and metadata without reading contents. Content
  work intentionally not requested neither erases nor renews earlier evidence.
- Check records plausible agreement, mismatch, or unresolved content. A matching
  sample never establishes an unidentified occurrence's Blob or refreshes its
  verification date. Full verification during Check is exact evidence; Q5
  defines when the sampling plan upgrades to Verify.
- Verify establishes the recognized Blob and, with confirmed location, the
  verified occurrence. It can recover existing Blob IDs and their semantic data.
- Stable, location-confirmed size or sample mismatch excludes the compared Blob
  for that occurrence. Failed access or an unstable read means unresolved, not
  different. A later sample match cannot conceal a known content contradiction.
- Metadata and native-identity differences alone do not establish changed
  content. Replacement keeps the old observation historical. A restore can use
  Q1's reviewed adoption; a moved inode provides only a candidate relationship.
- A file-only operation updates that file, not parent or sibling coverage.
  Replacement between enumeration and opening creates a fresh observation within
  the same scan; it does not require another scan session.
- Publish all terminal attempts as ordered inputs, including failures. A later
  successful retry can resolve an earlier failure; a later failure cannot vanish
  behind an earlier success. Keep original read, metadata, and location times.
  Never merge entries from different listing attempts into complete coverage.

A file without an established exact Blob association must be verified before it
can be used for Blob tagging or revisions. Existing Blobs, Lineages, and
revisions remain usable even without current occurrences. None of the scan
outcomes transfers their semantic records to unidentified content.

**Freshness policy:** Show per-entry observation, verification, and comparison
ages. A configurable horizon, provisionally two years after verification, caps
any freshness score even with repeated matching Checks. Only verification resets
the horizon. Zero means overdue; it is not proof of absence or corruption. The
score curve belongs to a versioned maintenance policy, while contradictions and
failures remain explicit. Never use the score as permission to establish a Blob
identity or carry another object's properties forward.

**Implementation consequence:** Requests and sessions specify `inventory`,
`verify`, or `check`. Inventory needs no content-read rows unless obtaining an
explicit stable metadata-only size exclusion. Shared queries apply section 7.3's
transition table; advisors suggest actions from the resulting states. An
exclusive application lock spans each scan, with short SQLite transactions for
durability. General arbitration between overlapping filesystem workers is
outside the prototype.

**Acceptance cases:** Inventory performs no content reads and preserves old
verification dates. A Check mismatch remains visible after a later Inventory. An
I/O failure cannot become a mismatch. An individual Verify does not refresh
siblings. Restored metadata or moved inode identity cannot create exact Blob
associations. A successful retry resolves only its own work; a later failure
remains visible. Rebuilding the same ordered history yields the same states.
Matching Checks cannot postpone the two-year horizon indefinitely. Other
database users wait until the scan releases exclusive access.

## Q4. Closing attempts and scans against later appends

**Status:** Resolved; lifecycle rules agreed. Concrete schema enforcement is
implementation work.

**References:** [Closure rules](DESIGN.md#94-closing-attempts-and-scans),
[scan schema](DESIGN.md#131-root-configuration-and-scanning),
[enumeration schema](DESIGN.md#132-observations-and-enumeration-attempts).

**Issue:** Append-only records and atomic publication do not, on their own,
prevent new entries from being appended to an enumeration that already has a
terminal result, or new selection rows from being attached to a published scan.

Such appends could change the answer produced from the same publication
boundary, breaking the interpretation contract. Q3's exclusive access removes
concurrent writers, but a later sequential command or recovery path can still
mistakenly append to an old attempt unless that state is checked.

For example, an Inventory run publishes a complete listing containing `a` and
`b`. A later command appends `c` using that old enumeration ID. Reopening the
same published run now appears to report three names, even though the scanner
never observed that listing. This is a database lifecycle issue.

**Decision:** Close each attempt when its terminal result is written, regardless
of success or failure. Reject later entries or measurements for that attempt;
retries use new attempts. Finalize each scan's remaining target results,
diagnostics, selected inputs, outcome, and any publication atomically. After
commit, reject additions to the closed scan, including failed or abandoned scans
that were never published. Publication cannot be attached afterward.

Recovery may close an unfinished session as abandoned after obtaining exclusive
access. Its unfinished attempts remain historical unfinished records; no
measurements are fabricated, and no later execution can complete them. Already
finalized work remains unchanged.

References to closed evidence remain valid. A later child read may refer to an
entry in a completed parent listing without joining that listing. Finalization
can select a completed attempt, and later scans or user actions can reference
old reads and baselines. Closure restricts evidence ownership and membership,
not ordinary references to history.

**Implementation consequence:** Enforce these rules through validated database
writes with constraints or triggers as appropriate. Schema work must distinguish
record existence from permission to append, enforce unique terminal records, and
allow publication within the finalization transaction without permitting
post-finalization inserts. Keep the existing atomic Blob/result/baseline
admission rule. Choose concrete DDL and transaction ordering during
implementation; this decision does not require another lifecycle table.

**Acceptance cases:** A completed listing rejects extra entries before or after
scan finalization. A later sequential command cannot add evidence or selection
rows to a closed scan. Failed and abandoned scans are also closed. Finalization
is atomic, recovery cannot reopen completed work, and later references to old
evidence do not alter its original membership or interpretation.

## Q5. Sampling protocol and baseline consistency

**Status:** Resolved; version-1 procedure and parameterized defaults agreed. Q8
later removed the database secret, and the text below describes the procedure
without it. Implementation must freeze shared test vectors and validate read
costs.

**Reference:** [Sampling policy](DESIGN.md#63-sampling-policy), including its
canonical encoding, selection pseudocode, fingerprint framing, and consistency
rules.

**Issue:** Verify and Check needed a shared, reproducible sampling procedure.
The initially suggested few fixed blocks provided too little coverage, while
blanket verification of small files could spend unnecessary reads. Restores and
same-size files with uncertain timestamps need a configurable content check
without attributing identity from filesystem metadata.

**Decision:** Use 16 KiB blocks and an 80% coverage anchor at 1 MiB. Below the
anchor, target 80% of the file. Above it, add 128 KiB of sampled bytes per
started doubling band. All four parameters are configurable. Calculate budgets
with exact integer arithmetic, clamp to file size, and account for a short last
block when rounding to whole blocks. The defaults select 52 blocks (832 KiB,
81.25%) at 1 MiB, 132 blocks (2.0625 MiB) at 1 GiB, and 212 blocks (3.3125 MiB)
at 1 TiB. These are read-budget choices, not probabilities of content equality.

Always include the first and last blocks where present. Derive a deterministic
BLAKE3 output stream from a fixed context string, the canonical policy, and the
file size. Read little-endian 64-bit words; rejection sampling gives unbiased
bounded integers. Use the specified Floyd loop to choose the required distinct
interior blocks uniformly, then sort offsets. Fix the procedure rather than
relying on a generic sampling API's implementation choices. Empty and one-block
files have explicit plans.

Hash the policy, file size, selected-block count, and each ordered block's
offset, actual length, and bytes under a second fixed context string. Persist
the 32-byte aggregate baseline only after an accepted full read. Check uses the
same selection and framing; coalesced reads do not change the logical block
boundaries. No sample bytes or per-block fingerprints enter durable outputs.
Block positions are public; sample tokens stay inside the catalog.

There is no separate small-file verification threshold. Check invokes Verify
when the rounded plan already covers the whole file, including empty files.
Otherwise, a sampled file without a compatible baseline remains unresolved and
prompts Verify; it is not silently read in full. A stable size mismatch against
a comparison Blob needs no content read.

The exact policy encoding is six little-endian unsigned 64-bit fields:
`version`, `block_size`, `anchor_size`, `coverage_numerator`,
`coverage_denominator`, and `growth_bytes`. The fraction is reduced. Version 1
fixes the hash contexts, budget rules, random-word mapping, Floyd loop, and
token framing in DESIGN.md. Policy changes create separate baselines; algorithm
changes need a new version. Paths, inode identities, timestamps, Blob IDs, and
scan IDs do not influence selection or the token. Fixed samples retain blind
spots, and repeated Checks do not accumulate new coverage.

For the same recognized Blob and canonical policy, baseline tokens must agree. A
discrepancy is an integrity error: preserve the old baseline, retain a failed
outcome and diagnostic, and do not overwrite it or misreport a routine content
change. This differs from a normal Check mismatch against a valid baseline.

**Implementation consequence:** Remove the independent `small_file_threshold`
from the session schema. Store canonical policy bytes, validate the version and
policy uniqueness, and enforce baseline equality on reuse. Implement shared
selection and framing for Verify and Check. Keep exact test vectors for empty,
short, partial-block, boundary, high-coverage, rejection, and collision cases.
Benchmark physical I/O and elapsed time as well as requested bytes; the default
80% read budget is not a promise of 20% less device I/O.

**Acceptance cases:** Both operations reproduce positions and tokens under the
same policy. Restore metadata changes do not change them. The 1 MiB case remains
sampled, full-coverage plans actually verify, missing baselines do not trigger
unrequested full reads, incompatible policies cannot compare, and baseline
conflicts fail without overwriting evidence. Unselected-byte changes can still
escape Check, as explicitly intended by the sampling trade-off.

## Q6. Idempotent acceptance of user actions

**Status:** Resolved; database witnesses belong to the command acceptance layer,
with both a server-issued token and a client request ID. Protocol encoding and
application-ledger schema remain implementation work.

**References:**
[Command acceptance and database witnesses](DESIGN.md#101-command-acceptance-and-database-witnesses),
[accepted-action provenance](DESIGN.md#135-accepted-action-provenance).

**Issue:** A frontend can submit an accepted action, lose the response after the
database commits, and submit it again. Atomic action/provenance storage prevents
partial records but does not prevent two complete operations from being created.

**Decision:** The server issues a unique, single-use witness for an operation
type. The client adds a unique request ID and submits the witness, request ID,
and operation payload. Retain the client request ID as part of the contract; it
identifies this submission rather than the client itself. Retries preserve all
three; an intentional repeat uses a new witness and a new client request ID.

On first acceptance, use one database transaction to validate the witness,
operation type, payload, and action preconditions and commit the operation, its
applicable accepted-proposal provenance, and a witness-consumption record
containing the client request ID, accepted payload, and durable result.
Serialize consumption so the witness can commit at most one operation. Rejection
or rollback creates neither consumption nor a partial operation.

An identical retry returns the original recorded result; a different operation
type, client request ID, or payload under the same witness fails. Recognize a
committed retry before applying action preconditions again: later catalog
changes do not make the original acknowledgment stale. Keep consumption and
result records across restart. Reporting only "already used" would leave a
client uncertain whether the original operation succeeded.

For scans, acceptance commits the queued scan request, not the filesystem scan.
A retry returns the same request; subsequent execution and status remain
separate. Semantic operations and root-binding activations return their existing
durable results in the same way.

**Architectural boundary:** A generic command acceptance layer owns this ledger
within the same database and transaction as the operation. It handles direct
commands and accepted advisor proposals. The essential catalog schema gains no
witness/client-request fields or dependencies. Provenance still explains the
reviewed decision and is distinct from the command receipt. Token format,
issuance representation, versioned payload comparison, API encoding, and ledger
DDL belong to application implementation; a network service is not required.

Do not prevent duplicates by making `(lineage_id, blob_id)` unique: repeated
content within a Lineage is an intentional semantic capability. Idempotency
belongs to action submission, not to Blob or revision equality, and does not
require persisting every generated suggestion.

**Acceptance cases:** A response lost after commit is recovered by an identical
retry, including after restart, without duplicating a scan request, semantic
operation, binding activation, or applicable provenance. Changing the request
ID, type, or payload under a consumed witness fails; concurrent submissions
consume it at most once. Rollback leaves neither a partial operation nor a
consumption record for the attempted first acceptance. Intentional repeats use
new identities and remain permitted.

## Q7. What a file is

**Status:** Resolved; decision incorporated into DESIGN.md.

**References:** [Terms and the four nouns](DESIGN.md#2-terms-and-boundaries),
[projection rules](DESIGN.md#73-projection-rules).

**Issue:** The design recorded paths, native identities, and filesystem metadata
but never said what a File is. Its only statement was negative: no durable
scanner-assigned identity for a file. "Occurrence", "occupant", and "slot"
filled the gap without definitions, and an observation row looked like a File
record. Readers disagreed about whether "the file" meant content, a path, or an
object on disk.

**Decision:** Four nouns carry the model. A **Blob** is which bytes. A
**Location** is where. An **Observation** is what one scan saw at a Location at
one time. An **Occurrence** is a Blob at a Location as far as the evidence
shows: a derived grouping of file observations with compatible continuity, whose
content evidence is verified, plausible, ruled out, or unidentified. It is the
file counterpart of a directory instance and has no stored identity.

"File" means only the object on disk. There is no File record and no File ID.
Facts about content attach to the Blob, facts about placement stay in
observations, and meaning that should survive edits and renames belongs to a
Lineage.

**Implementation consequence:** No table is added. The per-Location state
computed by section 7.3 is the occurrence. "Occupant" is retired in favor of
"occurrence".

**Acceptance cases:** An unchanged file listed by five scans in one identity
epoch yields five observations and one occurrence. Two verified hard links yield
two occurrences of one Blob. Replacing the file at a path ends one occurrence
and begins another; the earlier Blob, its tags, and its derived metadata are
unaffected. An unidentified occurrence has no Blob and cannot be tagged.

## Q8. Privacy boundary and plain content digests

**Status:** Resolved; decision incorporated into DESIGN.md. Amends Q5.

**References:**
[Content identity](DESIGN.md#4-exact-content-identity-and-privacy),
[privacy boundary](DESIGN.md#41-privacy-boundary),
[sampling policy](DESIGN.md#63-sampling-policy).

**Issue:** Content was recognized by a Match ID keyed with a database secret,
and the ordinary digest was never stored. The secret lived in the same database
as the Match IDs. It therefore protected only against a leak of Match IDs
without the rest of the catalog, and Match IDs were never exposed. The catalog
also holds paths, sizes, and tags, and with derived metadata it holds thumbnails
and perceptual fingerprints, which reveal more than a digest does. The keyed
scheme cost key derivations, a rekeying migration, keyed test vectors, and
incompatibility with ordinary checksums, and it obscured where the boundary
actually lies.

**Decision:** State the boundary as two rules. The catalog is as sensitive as
the managed files; nothing makes a leaked catalog safe. Outside the catalog,
content is named only by its random Blob ID, whose purpose is to keep content
identity out of other pipelines.

Recognize content by a plain BLAKE3 digest, stored privately and unique per
Blob. Remove the database matching secret and the Match ID. Sample positions and
tokens use BLAKE3's key-derivation mode with fixed context strings as a
domain-separated hash. Positions become a public function of policy and size.
That matters only against an adversary, which the non-adversarial baseline
already excludes. Content digests and sample tokens are never logged, exported,
or handed to other programs.

**Implementation consequence:** `blobs.match_id` becomes `content_digest`, and
`database_metadata` loses the secret. Restoring a catalog no longer depends on
preserving a secret. Scheme version 1 was never implemented, so it is redefined
in place. Test vectors need no keys.

**Acceptance cases:** The same bytes yield the same content digest, sample
positions, and sample token in two catalogs, and unrelated Blob IDs. A restored
catalog recognizes content with no secret. No content digest or sample token
appears in a log, diagnostic, exported reference, URL, filename, or extractor
input.

## Q9. Advisors and extractors replace "analysis"

**Status:** Resolved; the split is agreed and incorporated into DESIGN.md. The
names Advisor and Extractor are proposed.

**References:** [Advisors](DESIGN.md#10-advisors-suggest-user-actions),
[derived metadata and extractors](DESIGN.md#42-derived-metadata-and-extractors),
[derived-metadata schema](DESIGN.md#134-extractor-runs-derived-metadata-and-manifests).

**Issue:** "Analyzer" originally meant a heuristic that helps day-to-day
operation by finding patterns in occurrences and suggesting actions. Metadata
generation, such as format detection and perceptual fingerprints, was later
filed under the same word as "Blob analysis", and both shared a schema section.
The two differ in input, output, and cost: one reads the catalog and proposes
actions, the other reads file content and produces data.

**Decision:** Retire "analysis" and "analyzer". An **advisor** reads the catalog
and proposes suggestions. It reads no file content and causes no write until a
user accepts. An **extractor** reads the bytes of a verified Blob and produces
**derived metadata** attached to that Blob. It suggests nothing. An advisor may
read derived metadata. Only extractors and scans access the managed tree.

**Implementation consequence:** `blob_analyses` becomes `blob_derived_metadata`
with extractor columns, in its own schema section. `action_provenance` uses
advisor columns. The `analysis` schema group splits into `metadata` and
`advice`. Q11 later settled extractor identity and execution, and Q18 the
storage of large outputs.

**Acceptance cases:** Generating suggestions reads no file content and performs
no required database write. An extractor produces no suggestion. Derived
metadata attaches only to the Blob recognized by the read that supplied the
extractor's bytes. A new extractor version adds a record and overwrites none.

## Q10. Identity epochs survive reboots

**Status:** Resolved; decision incorporated into DESIGN.md. Amends Q1. How the
filesystem identity is read is implementation validation.

**References:**
[Bindings, epochs, and restores](DESIGN.md#33-bindings-identity-epochs-and-restores),
[projection rules](DESIGN.md#73-projection-rules),
[examples](DESIGN.md#74-examples).

**Issue:** The comparison context included the machine's boot instance, mount
namespace, and mount identity, so every reboot started a new identity epoch.
Continuity across an epoch boundary is unresolved, so each reboot detached every
directory listing and ended every occurrence together with its verification age.
Filestore targets PCs, which reboot routinely, not an always-on NAS. "Last
eligible verification" was also undefined, which hid the problem.

**Decision:** The comparison context is the persistent identity of the
filesystem holding the root: its UUID and type, with a subvolume identifier
where the filesystem has them. Boot instance, mount namespace, mount ID, and
device numbers are excluded. An epoch continues across scanner restarts,
remounts, and reboots while that identity agrees. Within an epoch, native
identity is compared by inode number and generation; device numbers are compared
only within one scan, to detect traversal boundaries.

An occurrence never spans epochs. A verification is eligible for an occurrence
when it belongs to that occurrence and no later content evidence contradicts it.
A new epoch now arises only from a new candidate binding, a different or
unidentifiable filesystem, or an explicit restore. Those cases go through Q1's
comparison and adoption.

**Implementation consequence:** `identity_epochs.runtime_context` becomes
`filesystem_context`. Supported-filesystem validation must establish how the
identity is read from the open root handle and which filesystems report a stable
one. Linux offers a generic filesystem-UUID ioctl (`FS_IOC_GETFSUUID`). A
filesystem that reports no stable identity is outside the supported baseline.

**Acceptance cases:** A reboot or remount of the same filesystem continues the
epoch; occurrences keep their verification ages and directories keep their
listing coverage. A changed device number alone does not start an epoch. A
different filesystem identity at the configured root starts a new epoch and
leads to candidate comparison. A replaced root on the same filesystem remains
replacement evidence, as in Q1.

## Q11. Extractor identity, runs, and execution

**Status:** Resolved; decision incorporated into DESIGN.md. Q18 later settled
storage of large outputs. Running an extractor outside a scan remains a proposal
in IDEAS.md.

**References:**
[Derived metadata and extractors](DESIGN.md#42-derived-metadata-and-extractors),
[read procedure](DESIGN.md#34-open-handles-and-scan-stability),
[schema](DESIGN.md#134-extractor-runs-derived-metadata-and-manifests).

**Issue:** Q9 separated extractors from advisors but did not say who an
extractor is or when it runs. Nothing told results apart when the same Blob is
reached from unrelated directories or by later runs. A run in one directory
could attach data to a Blob that already carried data from another run, with no
rule for whether the two agree, coexist, or conflict.

**Decision:** An extractor's output is a function of the bytes it read and of
its own identity. It must not depend on the file's name, Location, neighbors, or
the time, so a result holds wherever the content is found. Contextual statements
belong in link statements under Q13.

An extractor identifies itself by name, version, and configuration. A run is one
identity executing within one scan, and every output records its run and the
accepted full read that supplied its bytes. The catalog keeps one result per
Blob and identity. A rerun that reproduces it adds nothing. A different output
under the same identity is `extractor_output_conflict`: the existing result
stays, a diagnostic names both runs, and nothing from the conflicting run is
admitted for that Blob. A different version, configuration, or extractor adds
its own result alongside. Corrections are a fixed version run again, and a user
operation can retract a run from default views.

Extractors run only during the full reads of a Verify request that names them. A
streaming extractor is fed by the read loop. A seeking extractor runs after the
hash, on the same open handle, before the final handle comparison, and is
skipped when its result already exists. Outputs are provisional until the read
is accepted and are committed with the content result. A failed extractor leaves
the content result intact. Check runs no extractor.

**Implementation consequence:** The read loop has two attachment points and is
built with them in the first implementation step, before any extractor ships.
`scan_extractions` records what a request asked for, `extractor_runs` what ran,
and `blob_derived_metadata` references its run and read.

**Acceptance cases:** Identical bytes read by one identity in two unrelated
directories yield one result. A conflicting output is recorded and admits
nothing. A failed or timed-out extractor leaves the content result intact, and
outputs of an unaccepted read are discarded. Retraction removes results from
default views and deletes nothing.

## Q12. Manifests and converters

**Status:** Resolved; decision incorporated into DESIGN.md. Reopened on review
and changed: registered schemas are removed, and converters are registered
scripts under Q17. The earlier decision is recorded below.

**References:**
[Manifests and converters](DESIGN.md#121-manifests-and-converters),
[schema](DESIGN.md#134-extractor-runs-derived-metadata-and-manifests).

**Issue:** Descriptive data about files, such as sidecars, exports, and package
or mirror listings, should be queryable in the catalog. Two earlier sketches
failed. Free-form JSON with hand-made associations and paths into the document
was too loose for the volume involved. A Filestore file format that wrapped the
data together with Blob IDs needed a second copy of every manifest and could not
be added to a directory whose layout must not change.

**Decision:** A manifest is a plain file, read where it sits, with no Filestore
envelope and no Blob IDs. An extractor renders its content as JSON records: the
built-in `json` and `jsonl` extractors for files that are already JSON, and a
registered converter script (Q17) for any other format. Filestore knows no
manifest formats. There is one manifest per Blob and extractor identity (name,
version, configuration), and it has a public ID.

There are no registered schemas. A schema is not a Blob, and Filestore pins no
schema dialect. Validating the records is the converter's concern, in the same
way that checksums inside a manifest are the submitter's. Filestore requires
only that every record is valid JSON. Admission stays all or nothing: if the
converter fails, times out, or emits anything that is not a JSON record, no
manifest is created, the file remains an ordinary Blob, and a diagnostic says
why. A link's `entry` is still checked against the actual record.

This gives something up: the catalog no longer guarantees that records from two
different converters share a shape. Records of one extractor identity are
grouped by that identity.

A Verify request marks a file as a manifest by naming the extractor and its
configuration, and that request is the record of the user's decision. Records
are stored one row each as SQLite JSONB.

**Earlier decision and why it changed:** The first decision made a schema a Blob
holding a JSON Schema, parsed by a built-in `json-schema` extractor in a pinned
dialect and registered by a user operation under a unique name and version.
Every manifest named a registered schema, every record was validated against
it, and `manifest_schemas` and a `schema_id` on extractions and manifests
recorded this. The schema-as-Blob rule was a leftover from an earlier attempt at
bundles. A schema is a decision about how to read data, not evidence about the
tree, and with converters as scripts the converter already defines the record
shape and can check it.

**Implementation consequence:** `manifests` and `manifest_records` join the
extractor tables, together with Q17's `converters`. `manifest_schemas` and every
`schema_id` are removed. Section 1 of DESIGN.md says that the catalog holds data
derived from file contents, including a copy of what a manifest says.
Operational size limits are implementation work.

**Acceptance cases:** Marking a file as a manifest adds no file to the managed
tree and leaves the manifest untouched. A converter that fails, times out, or
prints a line that is not JSON creates no manifest and leaves an ordinary Blob
with a diagnostic. A JSON Lines file yields one record per line. Records from
two converters are accepted even when their shapes differ. A manifest may
describe another manifest with no special case.

## Q13. Link statements

**Status:** Resolved; decision incorporated into DESIGN.md. Q14 amends it: a
bundle's statement need not name a manifest.

**References:** [Link statements](DESIGN.md#122-link-statements),
[command acceptance](DESIGN.md#101-command-acceptance-and-database-witnesses),
[schema](DESIGN.md#136-semantic-identities-and-changes).

**Issue:** A manifest must be tied to the Blobs it describes without adding a
file to the tree. The mechanism needed answers to these questions. What happens
when a named path points to a file that may have been modified? Can a statement
name Blob IDs instead, and who is then responsible? How are links corrected
later? What happens when a Blob already carries links from an unrelated run or
directory? How does the submitting program identify itself?

**Decision:**

- A statement is JSON Lines submitted as a command. It names its submitter by
  name, version, and configuration, and one manifest by ID. The manifest is
  required unless the statement is a bundle, where it is optional (Q14). Each
  line links one Blob, optionally to one record and one entry inside the
  manifest, with an optional role.
- The header names the manifest by ID. Looking up a manifest from a path is the
  frontend's or the tool's job.
- A line names its file by Blob ID or by path. A Blob ID is taken as stated, and
  the submitter is responsible for it. A path is resolved from evidence already
  in the catalog and resolves only to a verified occurrence that later evidence
  leaves unchanged. A file that may have been modified is rejected as
  `modified_since_verification`; the remedy is to Verify it and resubmit.
- A statement never reads the filesystem and never triggers a scan.
  `observed_since` is how a submitter demands fresh evidence: it runs Inventory
  or Verify first and passes that scan's publication sequence. This follows the
  rule for the whole tool: scan first, then act.
- A statement is accepted or rejected as a whole. One invalid or unresolved line
  rejects it, and the rejection lists every failing line.
- `role` is stored and displayed, not interpreted. Advisors may read roles to
  propose actions.
- Links belong to their statement. Links from unrelated statements on one Blob
  coexist; none is merged or overridden.
- An accepted statement is immutable. A correction is a new statement that
  replaces the earlier one as a whole, and it may name a different manifest. A
  statement can also be withdrawn. Both leave history intact.

**Confirmed in review:** All five points that the proposal left to review:
rejecting a whole statement for one unresolved line, naming the manifest by ID
with path lookup left to frontends and tools, leaving `role` uninterpreted,
allowing a replacement to name a different manifest, and `observed_since`
instead of a statement that triggers its own scan.

**Implementation consequence:** `link_statements` and `manifest_links` join the
semantic tables, and a statement is a semantic operation that passes through the
command acceptance layer. Path resolution uses the interpretation component's
occurrence state. The API needs a lookup from a path or a Blob to its manifests,
so that a frontend or tool can find the ID to name. The text forms of public IDs
and of path components that are not valid UTF-8 are implementation work.

**Acceptance cases:** A statement naming only Blob IDs is accepted without
consulting filesystem evidence. A path whose later observation differs in size
or timestamps is rejected, and succeeds after Verify. One unresolved line
records nothing. A statement without a submitter identity is rejected. Two
unrelated statements linking one Blob both remain current. A replacement
supersedes the earlier statement in one transaction, and both remain stored.

## Q14. Bundles

**Status:** Resolved; decision incorporated into DESIGN.md. The detailed rules
were confirmed with Q13, and review made the manifest optional.

**References:** [Bundles](DESIGN.md#123-bundles),
[comparison report](DESIGN.md#33-bindings-identity-epochs-and-restores).

**Issue:** Some files form a unit whose directory layout must not change: a
mirror of a public directory, a tree bound by a Merkle root, a software package,
a directory the user simply wants frozen. The design had no identity for a tree,
by intent, and no way to say that a layout is part of what must be preserved.
Not every file with a manifest belongs to such a unit, and not every such unit
has a manifest.

**Decision:** A **bundle** is a link statement with `bundle: true` in which
every line has a relative path. It is a fixed mapping from relative path to
Blob, optionally together with a manifest. Some bundles never have a manifest:
a directory the user simply wants frozen. A bundle is declared by a user, never
inferred, and a manifest can be linked without one.

In the header, `manifest` is required for a statement that is not a bundle and
optional for a bundle. A line may give `record` or `entry` only when its
statement names a manifest. `role` is allowed either way, and `submitter` stays
required. A bundle declared without a manifest can later be superseded, through
`replaces`, by one that names a manifest.

**Rules:** A bundle is identified by its statement and defined by content, so it
can occur at one base directory, at several, or at none. Checking a directory
against it reuses the restore comparison, classifying each expected path and
counting unlisted files as added. The occurrence is `intact`,
`plausibly intact`, `damaged`, or `unresolved`. The check never reads manifest
records, so it and its states are the same with or without a manifest. Filestore
detects changes inside a bundle and does not prevent them, and it does not
interpret a Merkle root, checksum list, or signature found in a manifest.

**Implementation consequence:** `link_statements.manifest_id` becomes optional.
No table is added beyond Q13's. A scan request's comparison reference may be a
bundle and a base directory.

**Acceptance cases:** A linked manifest without `bundle` records no layout. A
bundle without a manifest is accepted, and a line in it that gives `record` or
`entry` rejects the statement. A statement that is not a bundle and names no
manifest is rejected. A bundle without a manifest can be superseded by one that
names a manifest. A bundle moved intact to another directory is `intact` at the
new base. One changed or missing expected path makes it `damaged`. Unlisted
files are counted as added and do not change the state.

## Q15. Scan request lifecycle

**Status:** Open.

**References:**
[Scan requests](DESIGN.md#51-operation-and-scope-are-independent),
[recovery](DESIGN.md#92-durable-staging-and-atomic-publication),
[command acceptance](DESIGN.md#101-command-acceptance-and-database-witnesses).

**Issue:** A scan request is durable and queued, and its execution is a separate
session. The design does not say what starts execution, whether a queued request
can be cancelled, or what becomes of a request whose session was abandoned.
Abandoned sessions are not resumed, but nothing says whether the request runs
again. `scan_sessions.request_id` has no stated uniqueness.

**Proposed direction:** A request has at most one session. The submitting
command executes it, or a separate run command does when requests were queued
behind another scan. A failed or abandoned session finishes its request; running
the work again is a new request with a new witness. A queued request with no
session can be cancelled by a user operation that records a terminal result.

## Q16. Process model and exclusive access

**Status:** Open.

**References:** [Exclusive access](DESIGN.md#91-one-scanner-explicit-attempts),
[command acceptance](DESIGN.md#101-command-acceptance-and-database-witnesses).

**Issue:** The design refers to a server and to frontends, and it requires a
process-lifetime lock and draining of other database users before a scan. It
never says whether the prototype is a command-line program, a long-running
process, or both, and it names no locking mechanism. The first implementation
step cannot start without this.

**Proposed direction:** One binary used as a command-line program. Each command
opens the catalog and takes an advisory lock on a lock file in the catalog
directory: shared for queries and semantic commands, exclusive for a scan. The
operating system releases the lock when the process exits, which gives the
process-lifetime guarantee. A long-running frontend is the same code taking the
shared lock per operation, not a separate architecture.

## Q17. External tools and converter scripts

**Status:** Resolved; decision incorporated into DESIGN.md. For the prototype,
a converter script is text stored in the catalog, registered under a name and
version; this may be reconsidered later. The details this decision left open
(how a converter receives its configuration, whether its deadline covers
installing its dependencies, and how converter names relate to the names of
built-in extractors) and the rules for records, requests, and registration were
decided for the prototype when manifests were built; see below.

**References:**
[External programs](DESIGN.md#42-derived-metadata-and-extractors),
[manifests and converters](DESIGN.md#121-manifests-and-converters),
[schema](DESIGN.md#134-extractor-runs-derived-metadata-and-manifests).

**Issue:** Some extractors need programs that Filestore does not contain:
decoders for thumbnails, and converters for manifests in formats Filestore does
not know. Q12 first called a converter something "the user supplies" without
saying what it is, how it receives the bytes, how it reports records, or how a
manifest can later be traced to the code that rendered it. The design also did
not say what the prototype may assume about tools installed on the host, and
PLANS.md recommended sandboxing decoders with `bwrap`.

**Decision:**

- A manifest in a format other than JSON or JSON Lines is rendered by a
  converter: a Python script with PEP 723 inline metadata. `uv` prepares the
  environment its metadata declares, and that environment's interpreter runs
  the stored script as a child of the scanner. (The decision first said "run
  with `uv run`", which starts Python as uv's own child, out of the scanner's
  reach.)
- Protocol. A converter is a seeking extractor: it runs after the hash, on the
  same handle, before the final handle comparison, with a deadline. The
  verified file is passed as an open, seekable descriptor (`/dev/fd/3`), never
  as a path, so the output is a function of the bytes. The script prints JSON
  Lines on standard output, one record per line, and exits with status 0 on
  success. Like any extractor it has an identity of name, version, and
  configuration (Q11), and a differing re-run is an `extractor_output_conflict`.
- Validating the records is the converter's concern. The documents advise, but
  do not require, that a converter declare its records as `pydantic` models and
  validate before printing, and that it pin its dependency versions in the
  inline metadata so its output stays reproducible.
- Converter scripts must be readable in the UI: a frontend shows the source of
  each converter, and a manifest's view leads to the script that rendered it.
- The prototype assumes a well-equipped, non-adversarial host. Built-in
  extractors shell out to mainstream tools (`ffmpeg`, `pdftoppm`, ImageMagick)
  with a deadline and without a sandbox. A missing tool is a diagnostic and no
  output; it never fails the content result.
- Where a job would need an obscure tool, prefer a `uv`-run PEP 723 script using
  established Python libraries over a niche or hand-rolled Rust dependency.
- Sandboxing decoders is out of scope for the prototype. A child still receives
  the open descriptor and never a path.

**Registration (decided for the prototype):** Scripts must be readable in the
UI. For the prototype a converter script is text in the catalog, not a Blob in
the managed tree and not linked to one. This may be reconsidered later. The
mechanism:

- Registering a converter is a logged user operation that carries the script
  text.
- The catalog stores the text under a name and version, unique as a pair and
  immutable; a changed script is a new version. DESIGN.md's `converters` table
  holds it.
- Filestore runs its stored copy, so every manifest traces to the exact script
  that produced it. A converter's extractor identity is its registered name and
  version, plus the canonical configuration it was run with.
- A Verify request names a converter by name and version
  (`scan_extractions.converter_id`), so the version that runs never depends on
  what was registered last.

**Decided when manifests were built:** The first decision has the owner's
agreement; the others are the coordinator's, for the prototype.

1. **Converters have their own namespace.** Converter names once shared the
   namespace of extractor identities with the built-in extractors (`json`,
   `jsonl`, `sniff`, `thumbnail`), and nothing reserved the built-in names: a
   converter registered as `json` would have made a Verify request that names
   `json` ambiguous, collided with the built-in's manifest under the rule of one
   manifest per Blob and extractor identity, and let a manifest's view lead to a
   script that did not render it. The candidates were (a) to reject
   registration under a built-in name, (b) to give converter identities their
   own namespace, or a kind in the identity tuple, and (c) to reference the
   converter from the manifest row. The decision is (b) with (c): a converter is
   never confused with a built-in extractor, whatever it is called, and one
   registered as `json` is allowed. A request names a converter as a converter,
   by name and version, not through the extractor's name; the identity under
   which a manifest is stored has a kind that says which rendered it; and a
   manifest rendered by a converter refers to the converter's row, so its view
   leads to the exact script. Built-in names need no reservation.
2. **Configuration.** A converter's configuration is a JSON object, `{}` by
   default, whose canonical JSON text is part of its identity, as an
   extractor's is. The script receives that text as its only command-line
   argument.
3. **Deadline.** One deadline covers the whole run, including `uv` resolving
   and installing the script's dependencies on first use. Its
   default is generous (120 s) and configurable like the thumbnail deadline. A
   run that times out while installing records a diagnostic and no manifest,
   like any timeout; the next Verify that names the converter finds the
   environment cached. First use needs network access.
4. **What a record is.** Any JSON value. `json` renders the document as one
   record. `jsonl` is strict: UTF-8, every line one JSON value, and only the
   final line terminator optional; a blank line, a byte-order mark, or trailing
   garbage fails the whole manifest. A converter's standard output is judged by
   the same rules. A manifest with no records (an empty JSON Lines file, a
   converter that prints nothing and exits with status 0) is valid.
5. **A manifest request belongs to a file target** of a Verify request.
   Directory targets and Check reject it. One file target may ask for more than
   one rendering.
6. **Registration runs nothing.** Registering a converter stores text; it runs
   neither the script nor `uv`. It rejects text that is not UTF-8, is empty, or
   exceeds a limit, and names and versions outside a conservative character
   set. The same name, version, and text again is an idempotent success; the
   same name and version with other text is a conflict. Converters are not
   removed. Amended after review: it also rejects a script without a PEP 723
   `# /// script` block, found by a text check by PEP 723's rule, since such a
   script could never run and cannot be removed.

IMPLEMENTATION.md 1.18 gives the limits the prototype chose and how it applies
these rules.

**Implementation consequence:** A converter runner has `uv` prepare the
script's environment, duplicates the read handle onto descriptor 3, runs the
stored script with the environment's interpreter as a child of the scanner,
under one deadline, and reads JSON Lines from standard output. `uv` and the mainstream tools are
expected on the host. Registration needs a semantic operation and
an API, and the readability requirement a frontend view of the source. The
extractor recipe in PLANS.md no longer mentions sandboxing.

**Acceptance cases:** A converter receives the file only as descriptor 3, and
its output does not depend on the file's name or Location. A converter that
fails, times out, or prints a line that is not JSON yields no manifest, an
ordinary Blob, and a diagnostic. Registering a changed script creates a new
version and leaves the earlier one unchanged. A manifest leads to the stored
script that rendered it. A missing external tool yields a diagnostic and no
output, and the content result stands.

## Q18. Thumbnails and the thumbnail override

**Status:** Resolved; decision incorporated into DESIGN.md.

**References:**
[Thumbnails](DESIGN.md#42-derived-metadata-and-extractors),
[override](DESIGN.md#11-lineages-revisions-and-tags),
[schema](DESIGN.md#136-semantic-identities-and-changes).

**Issue:** Thumbnails were the standard example of a seeking extractor, but
their sources, their storage, and when they are computed were not designed;
storage of large outputs was a proposal in IDEAS.md. A derived thumbnail can
also be the wrong picture, for example a frame grab of a video whose item has a
separate cover image, and the user had no way to choose a better one.

**Decision:**

- A thumbnail is derived metadata from a seeking extractor. It is computed only
  when a Verify request names that extractor, never by default.
- An image is scaled. A PDF gives its first page (`pdftoppm`). A media file
  gives its embedded cover image when it has one and otherwise a frame grab
  (`ffmpeg` for both). Q17's rules for external tools apply.
- Large outputs such as thumbnails are files in the catalog directory, named by
  Blob ID, as PLANS.md describes.
- A thumbnail override is a user operation, logged with before and after values
  and reversible, that sets "the thumbnail shown for Blob X comes from Blob Y".
  Y is named by Blob ID, not uploaded. Display resolves the override first (Y's
  thumbnail) and otherwise shows X's own thumbnail. The override attaches to
  content, so every copy of X shares it. It keeps working if Y's file later
  leaves the tree, because Y's thumbnail is in the catalog under Y's Blob ID.
  Clearing the override restores the derived thumbnail.
- An override is not derived metadata, because it is not a function of X's
  bytes. It is a semantic record, alongside tags.
- An advisor may propose an override from a link's `role`, for example a file
  linked with the role `thumbnail`.

**Y without a thumbnail (decided):** An override to a Blob that has no
thumbnail yet is rejected, with a message that names the remedy (Verify a file
holding Y with the thumbnail extractor; for content that gave no image, or that
the extractor does not handle, choose another Blob). The alternative considered
was to accept it and show X's own thumbnail until Y has one; an accepted
override would then show nothing of Y until a Verify with the thumbnail
extractor had made Y's. IMPLEMENTATION.md 1.13 says where the choice is made:
one constant.

**Implementation consequence:** `blob_thumbnail_overrides` joins the semantic
tables, with at most one row per Blob. DESIGN.md section 4.2 now specifies the
storage of large outputs. Running an extractor outside a scan remains a proposal
in IDEAS.md; Blobs verified before the thumbnail extractor existed get
thumbnails from a Verify that names it, which an advisor can propose.

**Acceptance cases:** No thumbnail is computed unless a Verify names its
extractor. An override shows Y's thumbnail at every occurrence of X, keeps
working after Y's file leaves the tree, and is logged with before and after
values. Clearing it restores X's derived thumbnail. An override changes no
derived metadata of X.

## Q19. How long a full read rules out other content

**Status:** Resolved; implemented in the prototype.

**References:** [Check](DESIGN.md#61-purpose),
[interpretation](DESIGN.md#62-interpretation),
[projection rules](DESIGN.md#73-projection-rules),
[bundles](DESIGN.md#123-bundles).

**Issue:** A Check may compare a file with a Blob the request names, and a
bundle check does so for every path. §6.1 says not to treat a Blob as plausible
when intervening usable evidence rules it out. Two kinds of evidence rule a
Blob out at a file: a size or sample comparison that differed, and a full read
that recognized other content. The first stands until a full read (§7.3); the
second had stood only while the file's size and timestamps were unchanged since
that read. So a bundle file edited between sampled blocks, found as other
content A1 by a bundle Verify, became `plausibly_intact` again on the next
bundle Check after nothing but a `chmod` (or a `chown`, a new hard link, an ACL
or xattr change), and the file itself went from verified A1, the truth, to
plausible A0, the Blob the full read had ruled out.

**Decision:** Both kinds have the same lifetime. At an occurrence whose
last full read recognized A, every Blob other than A is ruled out until the next
full read, whatever happens to the file's metadata meanwhile, as every Blob a
comparison ruled out there is. A ruled-out Blob is never sampled; a requested one
is still compared by size, and a file up to 1 MiB is read in full.

The consequence: a file legitimately rewritten in place to X after a full read
found A does not become plausible X by Check. A requested or bundle comparison
with X is not made, and the bundle check counts the path as changed, until a
Verify; this is how §7.3 treats a known contradiction. The usual Check of a
verified file that was modified compares it with A itself and is unaffected.

**Alternative considered:** Lift the exclusion when the file's size or modification time
changes, the changes that can come with new content, but not on a change time
alone. Its cost: an edit that keeps size and mtime (some tools restore the mtime
after writing) would again let a sample of a Blob the full read ruled out make
the file plausible, which is the failure above; and the rule would depend on
which timestamps a tool preserves.

**Acceptance cases:** A bundle file edited between sampled blocks is `damaged`
after a bundle Verify, and stays `damaged` on later bundle Checks, after a
`chmod`, and after a new hard link. Rewritten in place to the bundle's bytes, it
is `changed` ("not compared again") by a bundle Check and `intact` after a bundle
Verify. The usual Check of a modified verified file still makes it plausible on a
match.

## Other implementation decisions already recorded

[The implementation plan](DESIGN.md#15-implementation-sequence-and-acceptance-cases)
also leaves shared protocol test vectors, validation of the provisional sampling
parameters, supported filesystem validation, native metadata encodings,
operational resource limits, concrete SQLite DDL (including Q4 closure
enforcement), the interpretation component's query interface and reason-code
catalogue, extractor time limits, the text forms of public IDs and paths, Q6's
command protocol and application-ledger representation, and the freshness score
curve and presentation of mixed evidence for implementation. These remain
implementation work; they should not be mistaken for new contradictions in the
architecture. Schema migrations are absent by intent until the model settles,
and a schema change needs a fresh catalog.

Retain the settled boundaries through implementation: complete history
retention, explicit uncertainty, strict evidence attachment, independent content
and location outcomes, and transient advisor suggestions with durable accepted
actions. History growth is not a reason to weaken any of these contracts.
