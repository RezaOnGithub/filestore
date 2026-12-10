# Agent guidance

Filestore is a prototype that catalogs files in a directory tree it does not
own. A synchronous Rust core (`crates/filestore`) holds the catalog,
scanner, evidence interpretation, advisors, and semantic records. A server
(`crates/filestore-server`, binary `filestore`) runs every catalog job on
one worker thread behind an Axum API. The web UI lives in `web/` (Vite,
React, TypeScript).

Read before changing behavior:

* [README.md](README.md): what the prototype does and how to run it.
* [doc/DESIGN.md](doc/DESIGN.md): the model and its vocabulary (§2,
  terms), the read procedure (§3.4–3.5), Check (§6), the projection rules
  (§7.3), and publication (§9).
* [doc/IMPLEMENTATION.md](doc/IMPLEMENTATION.md): where and why the code
  departs from the design, and the edge cases it handles. Keep it current.
* [doc/PLANS.md](doc/PLANS.md): planned features and the extractor recipe.
* [doc/API.md](doc/API.md): the HTTP API reference. Update it in the same
  change as any route, request, or serialized response type.

## Commands

```sh
(cd web && npm install && npm run typecheck && npm run build)   # UI into web/dist
(cd web && npm run dev)          # open http://localhost:5173/#token=<token from <catalog>/token>
cargo build                      # workspace; reads web/dist at run time, works without it
cargo build --release            # realistic timings; embeds web/dist, fails without it
cargo test                       # unit + integration tests (create trees under .local/test-tmp)
cargo clippy --all-targets       # keep warning-free
target/release/filestore serve --catalog .local/cat --root <dir>   # http://127.0.0.1:7878/
target/release/filestore rebuild --catalog .local/cat              # projection must come out identical
target/release/filestore scan --catalog .local/cat verify --extractor thumbnail   # also make thumbnails
target/release/filestore link --catalog .local/cat < statement.jsonl # submit a link statement
target/release/filestore converter add --catalog .local/cat --name ia-files --version 2 < examples/converters/ia_files.py
python3 doc/schema_dot.py > doc/SCHEMA.dot                         # after any schema change
```

Before finishing a change: `cargo test`, `cargo clippy --all-targets` with
no warnings, and for UI changes `npm run typecheck && npm run build`.

## Invariants

These are the design's guarantees. Each is protected by tests;
`tests/scan.rs`, `tests/regressions.rs`, and `tests/limitations.rs` name the
scenarios.

1. **Evidence is append-only and closed.** Rows owned by a scan (observations,
   enumerations, reads, results, diagnostics, derived metadata, manifests and
   their records) are inserted only while the scan runs. They are never updated or deleted, and listing
   entries cannot be added after the listing's result. Triggers in
   `schema.sql` enforce this. Never weaken them; add triggers for new
   evidence tables.
2. **Measurements belong to the object actually opened.** Every open for a
   read or listing creates a fresh `opened` observation from the handle. The
   listing entry that prompted the work is only the trigger, and no property
   flows from one to the other.
3. **Content and location outcomes are independent.** Only a full read with
   a stable handle recognizes a Blob, and that admits it even if the
   location check fails. Only full recognition plus a `confirmed` location
   makes a file *verified*. A sample or size comparison never verifies,
   never sets `verified_at`, and never erases a contradiction.
4. **Absence comes only from a complete, stable, location-confirmed
   listing.** Failures, unvisited directories, and boundaries are gaps, never
   emptiness.
5. **The projection is deterministic and rebuildable.** `project.rs` must
   produce the same `occurrences` incrementally and from
   `project::rebuild`. End new scenario tests with
   `env.assert_rebuild_matches()`. If you change a projection rule, existing
   catalogs need `filestore rebuild`.
6. **Content digests and sample tokens never leave the catalog.** They
   must not appear in API responses, logs, diagnostics, suggestion IDs, file
   names, or extractor inputs. Content is named only by random public Blob
   IDs.
7. **Exclusive, serialized access.** `crates/filestore` stays synchronous:
   no async, no threads, one connection. In the server, every database
   access goes through `Handle::call` on the worker. Only status, progress,
   and cancellation bypass it, through shared memory.
8. **Advisors read the catalog only.** They read no file content and write
   nothing (`generating_suggestions_writes_nothing`). Accepting a suggestion
   records its provenance atomically with the resulting scan request,
   semantic operation, or link statements.
9. **Semantic changes are logged.** Every mutation of tags, Lineages,
   revisions, thumbnail overrides, link statements, bundle check
   dismissals, or converters writes a `semantic_ops` row with before/after
   values in the same atomic section.
   Revisions' content identity is immutable; identities are tombstoned,
   never deleted. Link statements are immutable except for withdrawal.
10. **The scanner never modifies the managed tree** and never follows
    symlinks or crosses mounts. All resolution beneath the root goes through
    `fsx` (`openat2` with `RESOLVE_BENEATH | NO_SYMLINKS | NO_XDEV`); do not
    add unconstrained `open` calls on paths under the root.

## Conventions

* **Transactions.** Use `catalog::atomic(&conn)` (savepoints), not
  `Connection::transaction`. Atomic sections nest inside the scanner's
  batch and the command ledger.
* **Errors.** `Error::Invalid` → 400, `NotFound` → 404, `Conflict` → 409
  (stale suggestions, reused request IDs). Use them deliberately; the UI
  shows the message. Every non-2xx `/api` response is
  `{"error": "<message>"}` (`ApiError` in `api.rs`), with one documented
  extension: a rejected link statement (`Error::Rejected`) adds
  `failures` (its first failing lines as data) and `failures_total`.
  Take request input
  with `ApiJson`, `ApiQuery`, and `ApiPath`, not Axum's own extractors,
  whose rejections are plain text.
* **API.** Every route and the shape of every request and response are
  documented in doc/API.md, with curl examples run against a real server.
  A change to a route, a request body, or a type the API serializes
  (including those in `query.rs`, `advise.rs`, `semantic.rs`, `scan.rs`)
  updates doc/API.md too.
* **Access token.** Every `/api` request needs the token from
  `<catalog>/token` as `Authorization: Bearer <token>`
  (`filestore-server/src/auth.rs`). The UI takes it from the `#token=`
  fragment of the URL `serve` prints and keeps it in localStorage
  (`web/src/api.ts`) once the server has accepted it. Static files need
  none, and every UI response forbids framing (`web.rs`). Never accept a
  cookie or any other credential a browser attaches by itself, and never
  put the token in served files, logs, or API responses. The threat model
  is other origins in the user's browser; README and doc/API.md state the
  limits, so keep their claims to what the code provides.
* **Paths.** Root-relative byte strings in the database. At the API
  boundary use `pathenc` (lossless `%XX` text form). `""` is the root.
* **Statuses.** Evidence statuses are computed once, in `query.rs`
  (`file_status`, `build`). The UI only presents them (`web/src/util.ts`
  `explain`, `STATUS_LABEL`). Add a status in both places and in
  `web/src/types.ts`.
* **Vocabulary** (DESIGN.md §2): Inventory, Verify, Check, *full read*,
  Blob, Location, Observation, Occurrence, Lineage, revision. Avoid "full
  scan" and "partial scan"; a limited scope is not a gap.
* **Schema changes.** Edit `schema.sql`, then regenerate `doc/SCHEMA.dot`
  and update `doc/schema_dot.py` (groups, notes, logical references) if you
  add tables. There are no migrations yet (`SCHEMA_VERSION = 1`): a changed
  schema needs a fresh catalog. Say so in the change description.
* **Extractors.** Follow the rules and recipe in doc/PLANS.md section 5.
  Outputs are a function of the bytes and keyed by
  `(name, version, config)`; bump `version` when output can change.
  `extract::registry()` lists them: `sniff` runs on every full read, the
  others only in a Verify that names them (Check refuses them). A seeking
  extractor (`thumbnail.rs`) runs external programs through `tool::run`,
  which passes the open handle as descriptor 3 and never a path, runs them
  in a scratch directory under `<catalog>/tmp/` that it removes afterwards,
  and stops them, with whatever they started, at a deadline, when they
  exit, and if the scanner dies; its version includes the versions the
  tools report. A run that fails records a diagnostic and an
  `extractor_failures` row (Blob and identity), which the backfill advisor
  reads; a run stopped because the scan was cancelled records a
  diagnostic only.
  Large outputs are files under `<catalog>/artifacts/<blob id>/`
  (`artifacts.rs`), written before the row that refers to them commits;
  opening a catalog removes files no row refers to. Tests substitute
  scripts for the tools through `Catalog::extraction`; tests that need the
  real tools skip, saying so, when one is missing.
* **Manifests and converters** (`manifest.rs`, `converter.rs`;
  IMPLEMENTATION.md 1.18). A file becomes a manifest only because a
  Verify's file target asks for it (`Target::manifests`). The built-in
  `json` and `jsonl` render from the bytes the read loop keeps;
  converters are registered scripts in a namespace of their own, run as
  seeking extractors through `tool::run`: `uv` prepares the script's
  environment, and its interpreter runs the script as the scanner's own
  child, never given a path. Admission is all or nothing, in the read's
  savepoint, one manifest per Blob and identity, compared by a hash of
  the records that never leaves the catalog. Tests substitute a script
  for `uv` (`fake_uv`); those that run the real one keep their catalogs
  at fixed paths (`env_named`), so that uv's cache does not grow. A page
  of records carries the links that name each record, so a view needs
  one request per page; `select` gives one element of each record
  instead. The UI treats files as manifests, shows them in a Manifests
  tab, and links files to records (`web/src/Manifests.tsx`,
  `manifestDialogs.tsx`, sharing the Declare dialog's parts in
  `bundleDialogs.tsx`).
* **Link statements and bundles** (`links.rs`, `bundles.rs`,
  `report.rs`; IMPLEMENTATION.md 1.17). A statement is accepted or
  rejected whole and resolves paths from the projection only, never the
  filesystem. Bundle checks are a rebuildable view written at
  publication: a function of the scan's evidence and the statement, so
  `project::rebuild` recomputes them and the snapshot includes them. The
  expected-tree report reads only the checked scan's evidence, and
  absence in it comes only from that scan's usable listings. The §12.2
  path rules live in one function, `links::judge`, which both a
  statement and `GET /api/files` (what declaring a directory would
  submit) apply. The `bundle-checks` advisor proposes scans that name a
  bundle (`Action::Scan::bundle`); its rules are in IMPLEMENTATION.md
  1.11. The `sidecar-links` advisor proposes link statements
  (`Action::LinkStatements`): `advise::link` submits them with the
  acceptance's provenance in one atomic section, and a line that no
  longer resolves records nothing (409). A statement may name a manifest; a line's `entry` is checked by
  `manifest::check_path` and looked up in its record by
  `manifest::lookup`, and bundle checks never read manifest records.
* **Tests.** Use the fixture in `tests/common/mod.rs`, which creates a
  catalog and root under `.local/test-tmp`. Build real trees and run real
  scans. Prefer an integration test over mocking the filesystem. A bug in
  evidence handling gets a regression test in `tests/regressions.rs`.
* **UI.** Mouse-driven and utilitarian; no component library. Fetch with
  `useApi` (it defers background refreshes while a scan holds the catalog).
  Views that carry JSON values as stored (records, the values links name)
  are fetched with `exactly` in `api.ts`, and shown with `jsonText` or
  `JsonValue`, so that numbers keep their text and objects their member
  order and duplicate keys.
  Send a `request_id` with mutations that go through the ledger (`api.ts`
  does). Show artifacts with `thumbs.tsx`, which fetches them with the
  token: an `<img src="/api/…">` cannot authenticate.

## Workspace hygiene

* Put scratch files, logs, throwaway scripts, demo catalogs, and test
  trees in `.local/`, which is gitignored. Do not use `/tmp`.
* `.local/trent-nelson-pdfs` is the user's test corpus. Never modify it.
  For experiments that change files, make a copy, for example
  `cp -a --reflink=always .local/trent-nelson-pdfs .local/demo-root`, which
  is instant on btrfs.
* A catalog is locked by the process using it. Stop a server before
  running CLI scans on its catalog. Stop background servers by PID; a
  `pkill -f` pattern can match its own shell command line.
* Commit only when asked. End commit messages with the co-author trailer
  the user requests.
