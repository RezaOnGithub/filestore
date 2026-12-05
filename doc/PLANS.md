# Filestore prototype: plans and recipes

This document plans the remaining work on the prototype described in
[IMPLEMENTATION.md](IMPLEMENTATION.md), in the order it is to be done, and
ends with a recipe for adding extractors. "§" refers to a section of
DESIGN.md, and sections of this document are referred to by number
("section 5"). File references are relative to `crates/filestore/src/`
unless stated otherwise.

## Scope

The prototype has these limits by intent. They are not gaps to close:

* **No schema migrations.** There is no migration and no backward
  compatibility until the model settles. A schema change needs a fresh
  catalog.
* **A scan has exclusive use of the catalog.** Queries and semantic
  operations wait while it runs. This is the intended way of working:
  scan, then act.
* **Linux only.**
* **One root per catalog.** Another root is another instance, with its own
  catalog.

## Order of work

0. **Housekeeping** (done): an embedded web UI, an access token for the
   API, one error shape, and an API reference.
1. **Thumbnails** (DESIGN.md §4.2 and §11; Q17, Q18). Items 1–4 (the
   backend) are built; the UI, the backfill advisor, and the override
   remain.
2. **Bundles** (§12.2, §12.3; Q13, Q14), with the link statements they are
   declared by. A bundle's manifest is optional, so bundles come before
   manifests.
3. **Manifests and converters** (§12.1; Q12, Q17), then link statements
   that name a manifest.
4. **Later:** tag browsing and search, and the restore comparison report.

Section 5 is the recipe for adding an extractor. Each step that adds
tables needs a fresh catalog (see Scope).

Several pieces of groundwork are shared between the steps:

| Groundwork | Built in | Needed by |
| --- | --- | --- |
| Request-level extractor selection (built) | step 1 | thumbnails, backfill, manifests |
| A comparison Blob per file target in Check/Verify | step 2 | bundles, "check this candidate after a move", restore report |
| An expected-tree comparison report | step 2 | bundles, restore report (§3.3) |
| Link statement tables and submission | step 2 | bundles, links to manifests |
| A rebuildable tag closure | step 4 | tag search, tag counts |

---

## 0. Housekeeping

Done. A release binary embeds the web UI and needs no source tree
(IMPLEMENTATION.md 3.4). Every `/api` request needs an access token, which
`serve` keeps in `<catalog>/token` and delivers to browsers through the URL
it prints (IMPLEMENTATION.md 2.4 and 3.3). Every API error has the shape
`{"error": "<message>"}` (3.3). [API.md](API.md) documents every route.

---

## 1. Thumbnails

DESIGN.md §4.2 and Q18 define thumbnails, §11 the override, and Q17 the
rules for external tools. Apart from one open detail of the override, this
step raises no new design questions. It builds, in order:

1. **Request-level extractor selection** (built). Add
   `extractors: Vec<ExtractorRequest>` to `ScanRequest` (Verify only):

   ```rust
   pub struct ExtractorRequest { pub name: String, pub config: String }
   ```

   * **Registry.** `extract::registry()` maps names to constructors.
     `sniff` stays in the default set.
   * **Recording.** `scans.policy` records what actually ran (name,
     version, config). That is the prototype's equivalent of
     `scan_extractions` and `extractor_runs`.
   * **Check stays extractor-free.** Check rejects extractor requests,
     per §4.2.

   As built, `config` is a JSON object in the request, stored in
   canonical form; the CLI takes `--extractor NAME[=SETTINGS]`.
2. **The seeking-extractor hook** (built) at the attachment point marked in
   `Run::stream`, as the recipe in section 5 describes.
3. **The thumbnail extractor** (built). Request-only, never in the default set.
   An image is scaled; a PDF gives its first page through `pdftoppm`; a
   media file gives its embedded cover image when it has one and otherwise
   a frame grab, both through `ffmpeg`. Section 5 lists the commands. A
   missing tool records a diagnostic and produces no output.
4. **Artifact storage and the artifact endpoint** (built), as section 5
   describes. Entries and Blob detail name a Blob's current thumbnail
   (`thumbnail`), so the UI needs no probing.
5. **UI.** The Blob panel and the Browse detail pane show the thumbnail. An
   optional thumbnail column in Browse loads images lazily.
6. **The backfill advisor.** It proposes "Verify N files whose content
   lacks a thumbnail" (section 5, step 6).
7. **The override.** A semantic operation sets or clears "the thumbnail
   shown for Blob X comes from Blob Y", with before and after values in
   `semantic_ops`. A `thumbnail_overrides` table, keyed by `blob_id` and
   holding `thumbnail_blob_id`, keeps the current overrides; it is the
   prototype's form of §13.6's `blob_thumbnail_overrides`.
   * **Display.** Every view of a Blob resolves the override first (Y's
     thumbnail artifact) and otherwise shows X's own thumbnail.
   * **UI.** The Blob panel offers "Use another Blob's thumbnail…", which
     takes a Blob ID, and "Clear".
   * **Open.** What happens when Y has no thumbnail yet (Q18) must be
     decided before this item is built.
   * An advisor that proposes an override from a link's `role` needs link
     statements, so it belongs to step 2.

**Tests.** Section 5 lists the extractor tests. For the override: every
occurrence of X shows Y's thumbnail; it keeps working after Y's file is
deleted and the tree is inventoried again; clearing restores X's own
thumbnail; both operations appear in History with before and after
values.

---

## 2. Bundles

DESIGN.md §12.2 and §12.3 define link statements and bundles, and Q13 and
Q14 record the decisions. A bundle may name no manifest, so this step
builds statements and bundles without manifests; step 3 adds them. The
plan keeps the design's semantics and maps them onto the prototype's
flatter schema.

1. **A comparison Blob for file targets.** Add
   `Target { compare_blob: Option<String> }`.

   `Run::check_file` uses it instead of `comparison_target` and records
   `compare_source = 'requested'`. This also implements the proposal's
   individual-file override (§13.1), useful for "Check whether this new file
   is the Blob that disappeared from over there".
2. **An expected-tree report module** (`report.rs`). Input: a mapping from
   relative path to expected Blob, a base directory, and the scan that
   checked it. Output, per §3.3:
   * every expected path classified exactly once as verified match, sample
     match, changed, missing, or unresolved;
   * files under the base outside the mapping counted as *added*;
   * structural differences listed;
   * the exception budget computed.

   Missing requires the containing directory to have a complete, stable,
   confirmed listing in the checked scan. An expected path under an
   unlisted directory is unresolved, never missing. The same module powers
   both bundle checks and, in step 4, the restore comparison report that
   section 1.3 of IMPLEMENTATION.md lists as omitted.
3. **Statement tables and submission.**
   * **Endpoint.** `POST /api/link-statements` takes a JSON Lines body: the
     header line, then one line per link, as in §12.2. It runs through the
     ledger, and the whole statement is accepted or rejected. Until step 3
     no manifest exists, so only bundles without a manifest can be
     accepted.
   * **Path resolution** maps §12.2's rules onto the projection. A `path`
     line resolves to Blob B only when all of these hold:
     * the current occurrence at that location is a file;
     * its `content = 'verified'` and `content_blob_id = B`;
     * its latest metadata equals `ev_*` (not *modified*);
     * `issue IS NULL`;
     * `last_seq >= observed_since` when given.

     The read behind it is `content_read_id`, and its opened observation is
     the "observation that showed the file unchanged".

     Failure reasons map directly:

     | Projection state | Reason |
     | --- | --- |
     | No current occurrence, or not a file | `location_unknown` |
     | Unidentified | `occurrence_unidentified` |
     | *Modified* | `modified_since_verification` |
     | Changed | `content_contradicted` |
     | Issue present | `evidence_unresolved` |
     | Too old | `observation_too_old` |
   * **Tables.** `link_statements` and `manifest_links` as in §13.6, with
     `semantic_op_id`, a nullable `manifest_id`, and
     `replaces_statement_id UNIQUE`. They are immutable except for
     `withdrawn_at`.
   * **Corrections.** Replacement and withdrawal are semantic operations.
4. **Declaring a bundle from a directory.** A bundle is a statement with
   `bundle: true`. Every line has a unique relative `path` (no `..`),
   optionally with `blob`. Lines without `blob` are resolved at
   `base` + `path`. The UI offers *Declare bundle* on a directory: it
   submits a statement with the directory as `base` and one `path` line
   for each file beneath it. A file that is not verified and unchanged
   fails with its reason, and the remedy is to Verify the directory and
   declare again.
5. **Checking a bundle at a base.**
   * *Check bundle at…* creates a Check (or Verify) request for the base
     directory with unlimited depth. Each expected file target uses
     `compare_blob` = the entry's Blob, so a moved bundle can be checked at
     its new base.
   * After publication the report module classifies the result as
     `intact`, `plausibly intact`, `damaged`, or `unresolved`, with added
     files reported separately. The report is stored in a
     `bundle_checks(scan_id, statement_id, base_location_id, state, report)`
     table.
   * The check reads no manifest records, so it is the same for every
     bundle.
6. **Display.** Blob views list current links per statement. A file's
   view marks the links of a bundle that occurs at its Location.
7. **The advisor.** It flags bundle occurrences that are no longer intact,
   or that changes since their last check have made stale. Another advisor
   proposes a thumbnail override from a link whose `role` is `thumbnail`
   (Q18).

---

## 3. Manifests and converters, then links to manifests

DESIGN.md §12.1 defines manifests and converters, and Q12 and Q17 record
the decisions.

1. **Built-in JSON extractors.** Two streaming extractors (see the recipe
   in section 5):
   * `json`: one record;
   * `jsonl`: one record per line.

   Each buffers at most a configured limit (for example 64 MiB) and fails
   with a diagnostic beyond it.
2. **Converters.**
   * **Registration.** A semantic operation (`register_converter`) stores a
     script's text under a name and version. The pair is unique and the row
     is immutable; a changed script is a new version.
   * **Runner.** A seeking extractor that runs the stored text with
     `uv run` under a deadline. It passes the read handle as
     `/dev/fd/3`, as section 5 shows for external tools, and reads JSON
     Lines from standard output. Its identity is the converter's name and
     version and the canonical configuration. How the configuration reaches
     the script is open (Q17).
3. **Manifest requests.** A file target gets an optional `manifest`:

   ```rust
   pub struct ManifestRequest { pub extractor: String, pub version: Option<String>, pub config: String }
   ```

   `extractor` is `json`, `jsonl`, or a registered converter, whose
   `version` the request names.
4. **Tables:**

   ```sql
   CREATE TABLE converters (
       id INTEGER PRIMARY KEY, name TEXT NOT NULL, version TEXT NOT NULL,
       script TEXT NOT NULL,
       semantic_op_id INTEGER NOT NULL REFERENCES semantic_ops(id),
       created_at INTEGER NOT NULL, UNIQUE (name, version)) STRICT;
   CREATE TABLE manifests (
       id INTEGER PRIMARY KEY, public_id TEXT NOT NULL UNIQUE,
       blob_id INTEGER NOT NULL REFERENCES blobs(id),
       extractor TEXT NOT NULL, version TEXT NOT NULL, config TEXT NOT NULL,
       record_count INTEGER NOT NULL, scan_id INTEGER NOT NULL REFERENCES scans(id),
       read_id INTEGER NOT NULL REFERENCES reads(id), created_at INTEGER NOT NULL,
       UNIQUE (blob_id, extractor, version, config)) STRICT;
   CREATE TABLE manifest_records (
       manifest_id INTEGER NOT NULL REFERENCES manifests(id),
       ordinal INTEGER NOT NULL, data BLOB NOT NULL,   -- SQLite JSONB
       PRIMARY KEY (manifest_id, ordinal)) STRICT;
   ```

   The closure triggers (insert only while the scan runs) and the immutable
   and no-delete triggers apply as they do for `derived_metadata`.
   `converters` gets immutable and no-delete triggers too.
5. **Admission.** In `Run::admit`, a manifest request requires *every*
   record to be valid JSON; Filestore checks no shape. Admission is all or
   nothing: if rendering fails, times out, or yields anything that is not a
   JSON record, no manifest is stored, the Blob stays an ordinary Blob, and
   a diagnostic says why. Records are inserted with the manifest in the
   read's savepoint, so they are admitted with the content result and do
   not depend on publication (§9.3).
6. **UI.**
   * The file detail pane gets "Treat as manifest…" (choose `json`,
     `jsonl`, or a registered converter; this creates a Verify request for
     that file).
   * A Manifests tab lists manifests and their records. Records can be
     filtered with JSON paths (`json_extract`, `json_each`). A manifest's
     view links to the script of the converter that rendered it.
   * A Converters list shows every registered converter with its source,
     and registers new ones.
7. **Lookup.** An API query from a path or a Blob to its manifests, so a
   frontend or tool can find the manifest ID that a statement names (Q13).
8. **Link statements that name a manifest.** Submission accepts
   `manifest`, and lines may then give `record` and `entry`; a named entry
   must resolve in the actual record. Blob views show each link's manifest
   entry. An advisor proposes sidecar links: a verified `x.json` that is a
   manifest, next to a verified `x.mp4`.

### Risks and open questions

* Large manifests (millions of records) need streaming parsing and
  batched inserts. The 64 MiB buffer limit is a first guard.
* `uv run` may install a converter's dependencies on first use. Whether
  the deadline covers that is open (Q17).

---

## 4. Later: tag browsing and search, and the restore report

### Tag browsing and search

#### Current state

* **Tags tab.** Lists hierarchies as trees with usage counts. Selecting a
  tag lists the Blobs (with their current paths), Lineages, and revisions
  carrying it or any descendant tag (`semantic::tag_targets`).
* **Browse.** A marker shows tagged content; the detail pane lists tags and
  allows removal.
* **Blobs tab.** Filters for *tagged* and *in a Lineage*, plus a path/Blob
  ID substring search.
* **`GET /api/search`.** A path substring search. The UI uses it only in the
  "Add revision" picker.

There is no way to combine conditions ("Topic/Hashing, verified, PDF, under
`papers/`"), no free-text name search in the UI, and no tag reorganization
beyond renaming.

#### Goals

* **One "Find" view.** Combines tag facets, evidence status, format, path,
  and name text, and returns files (current occurrences) as well as Lineages
  and revisions.
* **Respect the evidence model.** Matches through Blob tags are exact only
  for *verified* files. Plausible or modified files show dimmed tags, as in
  Browse, and can be excluded.
* **Respect assignment scopes (§11).** Queries say whether they match Blob,
  Lineage, or revision assignments, or any of them. There is still no
  synthesized "effective tag".
* **Fast at 100k–1M locations.**

#### Backend

1. **Tag closure.** Add a rebuildable `tag_closure(ancestor_id,
   descendant_id, depth)` table. Semantic operations maintain it in the same
   transaction as tag creation (and later reparenting), and
   `project::rebuild` can recompute it. "Tag X including descendants" then
   becomes a join instead of the in-memory walk in `TagIndex::subtree`.
2. **Name index.** Add an FTS5 table
   `location_text(location_id, name, path)` with `tokenize='trigram'`, which
   gives fast case-insensitive substring search. The scanner inserts a row
   whenever it interns a new location (`Run::child_location`). Names that are
   not UTF-8 are indexed lossily; this affects search only, since storage
   stays lossless. The index is rebuildable from `locations`.
3. **A structured query endpoint.** `POST /api/find` takes a JSON body
   rather than a string language, so the UI can build it from facets:

   ```json
   {
     "tags": [{"tag": "tag_…", "descendants": true, "scope": "blob"}],
     "tags_mode": "all",
     "status": ["verified", "plausible"],
     "formats": ["pdf"],
     "under": "papers",
     "text": "hash",
     "size": {"min": 0, "max": null},
     "kinds": ["file", "lineage", "revision"],
     "limit": 500
   }
   ```

   * **SQL.** The query is compiled to SQL over `occurrences` (current, in
     the active epoch), joined with `tag_assignments` through the closure,
     `derived_metadata` (for format), and the FTS table.
   * **Status.** Status filters reuse `query::file_status`, so Find and
     Browse agree.
   * **Results.** File results reuse `EntryView` with an added `path`
     column. Lineage and revision results reuse the existing summaries.
   * **Facet counts.** Counts per tag, status, and format for the current
     result set are returned so the UI can show them. They are cached per
     `(publication_seq, semantic_ops count)`.
4. **Conflict view.** For a Lineage, report hierarchies in which the
   Lineage, its revisions, and their Blobs select *different* tags. §11
   requires these to be shown as conflicting contextual assignments, not
   merged.
5. **Tag management operations.** Each is a semantic operation with
   before/after values:
   * reparent within a hierarchy (cycle check);
   * merge tag A into B (moves assignments; A is tombstoned);
   * tombstone (the name stays reserved);
   * rename a hierarchy.

   Tombstoned tags stay resolvable in history and drop out of pickers.

#### UI

* **Find tab.**
  * The left panel holds facets: each hierarchy as a collapsible tree with
    counts and tri-state checkboxes (include, exclude, ignore), then status
    chips, formats, and an "under directory" picker.
  * A free-text box sits on top.
  * The results table is Browse's entry table plus a path column. It has the
    same selection bar (Inventory, Verify, Check, Tag, Add to Lineage) and
    "Open in Browse".
* **Entry points.**
  * Clicking a tag anywhere (Tags tab, tag chips, detail pane) opens Find
    with that tag selected.
  * The Tags tab gains drag-and-drop or menu actions for reparenting and
    merging.
* **Saved searches** live in `localStorage` at first and could become
  catalog objects later.

#### Tests

* **Closure.** The closure equals a recursive CTE after any sequence of
  tag operations, and after rebuild.
* **Scope.** A Blob tag never matches a revision-scoped query, and vice
  versa.
* **Exactness.** Plausible occurrences match only when requested. Results
  for ended or previous-epoch occurrences appear only as history.
* **Names.** FTS results match `LIKE` results for ASCII names, including
  `%` and `_` literals.

### Restore comparison report

Restore adoption reuses step 2's report module. The reference is the
previous epoch's verified view (path → Blob) at a frozen publication
sequence; the candidate is a scan of the new root before adoption. That
needs the candidate-binding concept: scans recorded against a new epoch
that is not yet active.

---

## 5. Recipe: adding an extractor

### How extractors fit today

* **The trait** (`extract.rs`):

  ```rust
  pub trait StreamExtractor {
      fn name(&self) -> &'static str;
      fn version(&self) -> &'static str;
      fn config(&self) -> String;          // canonical encoding of every setting
      fn feed(&mut self, data: &[u8]);     // bytes in file order
      fn finish(&mut self) -> Option<Value>;
  }
  ```

* **Registration.** `extract::registry()` lists the extractors by name,
  each in the default set (run on every full read) or request-only (run
  only in a Verify that names it), with a function that canonicalizes its
  settings and one that makes it.
* **Execution.** `Run::stream` (`scan.rs`) feeds every chunk of every full
  read to the streaming extractors, alongside BLAKE3 and the sample token.
  Afterwards it calls `finish` only if the read had no I/O error, and then
  runs the seeking extractors (`Run::seek`) on the same handle.
* **Admission.** `Run::admit` stores each output in `derived_metadata`,
  keyed by `(blob, name, version, config)`, in the same savepoint as the
  content result, and only when the read is accepted (stable, complete,
  recognized). If a later run with the same identity produces a different
  payload, the first result is kept and an `extractor_output_conflict`
  diagnostic is recorded.
* **Display.** The Blob panel in the UI shows every output's JSON.
  `query::format_label` turns `sniff` output into the *Content* column's
  format text; `thumbnail` in entries and Blob detail names the current
  thumbnail artifact.

### Rules every extractor must follow

1. **A function of the bytes.** No file name, path, time, environment, or
   network. The same bytes, name, version, and config must always give the
   same output. Otherwise the second run records a conflict.
2. **Identity.** Bump `version` whenever the output for some input could
   change. Put every output-affecting setting in `config`, in canonical form
   (for example sorted JSON).
3. **Bounded and cheap.** Use constant memory or a stated cap. Streaming
   extractors in the default set run on *every* full read, including
   Check's full reads of small files; anything costly must be
   request-only.
4. **Privacy (§4.1).** Outputs stay inside the catalog. Never emit a
   content digest or anything matchable against public hash lists (a
   SHA-256 of the file, for example) into fields the API returns. If such a
   value is needed for an export, it belongs to an explicit export command,
   not to derived metadata shown in the UI.
5. **Report, don't suggest.** Extractors produce data. Suggestions come
   from advisors reading that data.

### Adding a streaming extractor

Example: `textstats`, which reports line counts and whether a text file is
valid UTF-8.

1. **Implement the trait** in `extract.rs` (or a new module):

   ```rust
   #[derive(Default)]
   pub struct TextStats {
       lines: u64,
       nul: bool,
       invalid_utf8: bool,
       carry: Vec<u8>, // incomplete UTF-8 sequence from the previous chunk
   }

   impl StreamExtractor for TextStats {
       fn name(&self) -> &'static str { "textstats" }
       fn version(&self) -> &'static str { "1" }
       fn config(&self) -> String { "{}".into() }

       fn feed(&mut self, data: &[u8]) {
           self.lines += data.iter().filter(|&&b| b == b'\n').count() as u64;
           self.nul |= data.contains(&0);
           if !self.invalid_utf8 {
               let mut buf = std::mem::take(&mut self.carry);
               buf.extend_from_slice(data);
               match std::str::from_utf8(&buf) {
                   Ok(_) => {}
                   Err(e) if e.error_len().is_none() => self.carry = buf[e.valid_up_to()..].to_vec(),
                   Err(_) => self.invalid_utf8 = true,
               }
           }
       }

       fn finish(&mut self) -> Option<Value> {
           if self.nul { return None; } // binary: no output rather than a misleading one
           Some(json!({"lines": self.lines, "utf8": !self.invalid_utf8 && self.carry.is_empty()}))
       }
   }
   ```

   Returning `None` from `finish` means "nothing to say for this Blob"; no
   row is stored. The example copies each chunk into `buf` for brevity. A
   production version should validate in place and keep only the trailing
   incomplete sequence.

2. **Register it** in `extract::registry()`, either in the default set or
   request-only, with a function that canonicalizes its settings.
3. **Test chunking invariance.** Add a unit test that feeds the same bytes
   in several chunk sizes and asserts identical output, the way `sniff` is
   tested.
4. **Test it end to end.** Add an integration test in
   `tests/semantic.rs` (or a new file) that verifies a tree and asserts the
   `derived_metadata` rows. Re-verify and assert that nothing new is stored.
5. **Surface it, if useful.** The Blob panel shows it automatically. For a
   table column, add a lookup in `query::entries` next to the `sniff`
   format lookup, and a field in `EntryView` and `web/src/types.ts`.
6. **Document it.** Record the extractor in IMPLEMENTATION.md (section 1.10) and
   its cost in the defaults table.

### Adding a seeking extractor: thumbnails (step 1)

A thumbnailer needs the whole file through a seekable handle and often an
external decoder, so it cannot be a streaming extractor. The framework
below implements §4.2's second attachment point and the
`with-blob` idea in IDEAS.md.

Built (`extract.rs`, `scan.rs`, `tool.rs`, `thumbnail.rs`,
`artifacts.rs`); IMPLEMENTATION.md 1.10 describes the result. Where it
differs from the sketch below: the trait's `version` and `config` return
`&str`, `run` also receives the streaming outputs and returns a
`SeekOutput` or a `SeekError` (missing tool, timeout, failure); tools run
in their own process group, killed as a whole at the deadline; the
commands are those of the table in IMPLEMENTATION.md 1.10 (`pdftoppm`
writes to standard output only without an output prefix, and `ffprobe`
chooses between cover and frame); and an artifact's name hashes the
version with the configuration, because a version that includes tool
versions is long and may hold any character.

**1. Trait.**

```rust
pub struct ArtifactOut { pub media_type: String, pub bytes: Vec<u8> }

pub trait SeekingExtractor {
    fn name(&self) -> &'static str;
    fn version(&self) -> &'static str;   // include the external tool's version
    fn config(&self) -> String;
    /// Decide from the streaming outputs of the same read (e.g. `sniff`).
    fn applies(&self, size: u64, streamed: &[(&str, &Value)]) -> bool;
    /// Run against the already-hashed handle. Must not modify anything.
    fn run(&self, file: &File, deadline: Instant) -> Result<(Value, Option<ArtifactOut>), String>;
}
```

**2. Call site.** In `Run::stream`, at the existing comment "Seeking
extractors would run here", after the read loop and *before* the final
`fsx::meta_of` stability check, so the handle comparison covers the
extractor's time as §3.4 requires:

* look up the Blob by digest (a read-only `SELECT`; the Blob may not exist
  yet);
* skip an extractor whose `(blob, name, version, config)` result already
  exists (§4.2);
* otherwise run it with a deadline and add its output to `Stream.outputs`.

A failure or timeout records a diagnostic and adds no output. The content
result is unaffected. Because no write transaction is open during large
reads (`LARGE_READ`), slow extractors do not hold the database.

**3. External tools without trusting paths.** Never pass the file's path:
it may have changed since the read. Instead, duplicate the open handle into
the child and pass `/dev/fd/3`:

```rust
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;

let fd = file.as_raw_fd();
let mut cmd = std::process::Command::new("pdftoppm");
cmd.args(["-png", "-singlefile", "-scale-to", "256", "/dev/fd/3", "-"])
   .stdout(std::process::Stdio::piped());
// SAFETY: dup2 and fcntl are async-signal-safe; this runs in the child before exec.
unsafe {
    cmd.pre_exec(move || {
        // dup2 onto itself would keep FD_CLOEXEC, so clear it explicitly in that case.
        let r = if fd == 3 { libc::fcntl(3, libc::F_SETFD, 0) } else { libc::dup2(fd, 3) };
        if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
    });
}
```

Opening `/dev/fd/3` in the child reaches the same inode even if the path
was renamed meanwhile, and the child gets its own file offset. Kill the
child at the deadline (poll `try_wait`, then `kill`).

The prototype assumes a well-equipped, non-adversarial host (Q17), so
decoders run without a sandbox. A missing tool is a diagnostic and no
output; it never fails the read. Prefer mainstream tools. Where a job
would need an obscure one, prefer a `uv`-run script with PEP 723 metadata
that uses established Python libraries, run the same way as a converter
(section 3), over a niche or hand-rolled Rust dependency. Possible tools:

| Format (from `sniff`) | Tool |
| --- | --- |
| PDF | `pdftoppm -png -singlefile -scale-to 256 /dev/fd/3 -` |
| Images | `magick /dev/fd/3[0] -thumbnail 256x256 -strip png:-`, or the `image` crate in-process for common formats |
| Media: the embedded cover image | `ffmpeg -nostdin -i /dev/fd/3 -map 0:v -map -0:V -frames:v 1 -vf scale=256:-1 -f image2pipe -vcodec png -` (exits with an error when there is no cover) |
| Video without a cover: a frame grab | `ffmpeg -nostdin -i /dev/fd/3 -vf thumbnail,scale=256:-1 -frames:v 1 -f image2pipe -vcodec png -` |

**4. Artifact storage**, as DESIGN.md §4.2 and Q18 decide:

* Small JSON stays in `derived_metadata.payload`.
* Artifacts are written to
  `<catalog>/artifacts/<blob public id>/<name>-<version>-<blake3(config)[..8]>.<ext>`.
  The write is atomic (temp file plus rename) and happens before the result
  savepoint commits. The path is named by Blob ID, never by digest, and it
  stays inside the catalog's privacy boundary.
* The payload records `{"artifact": "<relative path>", "media_type": …,
  "size": …, "blake3": …}`. The artifact hash lets a re-run detect
  nondeterministic output as an `extractor_output_conflict`.
* Make output reproducible. `-strip` and PNG chunk exclusions remove
  timestamps that encoders otherwise embed.
* Orphaned artifacts (written before a crash rolled back their row) are
  garbage. A startup sweep removes files with no referencing row.

**5. API and UI.**

* `GET /api/blobs/{id}/artifacts/{name}` looks up the payload through the
  worker and streams the file from the catalog directory. It never reads the
  managed tree.
* The Blob panel and the Browse detail pane show the thumbnail. An optional
  thumbnail column in Browse can load images lazily.

**6. Selection and backfill.**

* Thumbnails are request-only, not default (step 1): Verify with
  `extractors: [{"name": "thumbnail", "config": "{\"size\":256}"}]`.
* For content verified before the extractor existed, an advisor proposes
  "Verify N files whose content lacks a thumbnail". This is the
  `extract --missing` idea in IDEAS.md, expressed as an ordinary Verify of
  selected files, so it reuses the read procedure, stability checks, and
  exclusive access.

**7. Tests.**

* Fake-tool tests use a shell script that writes a fixed PNG, to check:
  * the call site and stability coverage;
  * skip-if-present;
  * timeout handling (a script that sleeps);
  * conflict detection (a script that varies its output).
* A file modified while the tool runs yields an unstable read and no stored
  artifact.
* A missing tool yields a diagnostic and no output, and the content result
  stands.
* An integration test with `pdftoppm` is skipped when the tool is absent.

**Cost.** Thumbnailing is far slower than hashing, so a thumbnail Verify of
a large archive should be scoped (by directory, or by format via an advisor)
and cancellable between files, as all scans are. Starting one process per
file costs about 5–50 ms. Formats that the `image` crate handles are better
done in-process.
