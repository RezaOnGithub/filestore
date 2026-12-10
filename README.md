# Filestore prototype

An end-to-end prototype of the design in [doc/DESIGN.md](doc/DESIGN.md):
a synchronous Rust scanner and catalog, an Axum server that serializes all
catalog work onto one worker thread, and a mouse-driven web UI.

Filestore catalogs files in an ordinary directory tree that you keep editing
with other tools. It records what each scan observed, recognizes exact content
(Blobs) by full reads, compares cheaply by sampling, keeps every observation
as history, and lets you record meaning (tags, Lineages of revisions) on the
content. The interface makes the strength of each piece of evidence visible:
*verified*, *plausible*, *modified?*, *changed*, *unidentified*, *gone*.

## Running it on your own data

Requirements: Linux 5.6+ (for `openat2`), Rust 1.88+, Node 20+. Thumbnails
need ImageMagick 7 (`magick`), `pdftoppm` (Poppler), and `ffmpeg` with
`ffprobe` on the `PATH`; without one of them the formats it handles get
none, and the rest works. Converters, which render manifests in formats
other than JSON, need [`uv`](https://docs.astral.sh/uv/) on the `PATH`,
and network access the first time each one runs, to install its
dependencies.

```sh
cd web && npm install && npm run build && cd ..
cargo build --release        # embeds the UI built into web/dist
target/release/filestore serve --catalog ~/filestore-catalog --root ~/Documents
# open the URL it prints: http://127.0.0.1:7878/#token=…
```

* Build the UI first. The release binary embeds it, so the binary is
  self-contained: copy `target/release/filestore` anywhere and run it from
  there. A release build without `web/dist` fails and says to build the UI.
  Debug builds read `web/dist` from the source tree while they run, and
  serve only the API while it is missing.
* `--root` is only needed the first time; it creates the catalog. The catalog
  directory must be **outside** the root, and vice versa.
* **Access token.** The API answers only requests that carry a token.
  `serve` creates it on first start in `<catalog>/token`, readable only by
  you, and prints the URL to open. The UI takes the token from that URL,
  keeps it in the browser's local storage for this address, and removes
  it from the address bar; later the plain address works, also after a
  restart, because the token stays the same. Other tools send
  `Authorization: Bearer <token>` with the token from that file; the API
  is described in [doc/API.md](doc/API.md).
  * *What it stops:* requests from any other origin in your browser (other
    sites, DNS-rebinding host names, pages on other local ports) and any
    local program that cannot read the token. Against other accounts on
    the machine the protection is best-effort.
  * *Where the token can be read:* the token file, the startup output of
    `serve`, the browser's storage for this address, and the browser's
    history, which keeps the URL you first opened even though the UI
    removes the token from the address bar.
  * *A known limit:* the token stays the same across restarts, and an open
    UI tab keeps polling. Another local user who listens on the server's
    port while `serve` is stopped receives the token from an open tab's
    requests, or can serve their own page at that address on your next
    visit. Delete `<catalog>/token` to get a new token at the next start.
  * Keep the catalog directory private to you (`chmod 700`). New catalogs
    are, and `filestore` warns when one is not.
* The scanner only reads: it never modifies, moves, or deletes your files.
  The catalog is as sensitive as the files, though: it holds paths, sizes,
  content digests, tags, and thumbnails (under `<catalog>/artifacts/`).
* For a first try, point `--root` at a directory with a few thousand files.
  Verify reads every byte (the 4.4 GiB test corpus takes about 10 s on an
  SSD once cached; your disk sets the pace). Inventory is cheap.
* Stop the server with Ctrl-C. A running scan is cancelled and its completed
  work is published first. If the process dies instead, the next start
  records that scan as *abandoned*, and none of its evidence becomes current.

The test corpus from `.local` works too:

```sh
target/release/filestore serve --catalog .local/catalog --root .local/trent-nelson-pdfs
```

### Command line

The same binary runs scans without the UI. It takes the same exclusive
catalog lock, so it cannot run while the server holds that catalog.

```sh
filestore init    --catalog DIR --root DIR
filestore scan    --catalog DIR inventory|verify|check [PATH ...] [--depth N] [--extractor NAME[=SETTINGS]]
                  [--manifest json|jsonl|converter:NAME@VERSION[=CONFIG]]
filestore suggest --catalog DIR      # print the advisors' suggestions
filestore rebuild --catalog DIR      # recompute the projection, compare with the incremental one
filestore link    --catalog DIR < STATEMENT.jsonl   # submit a link statement, e.g. declare a bundle
filestore converter add  --catalog DIR --name NAME --version VERSION < SCRIPT.py   # register a converter
filestore converter list --catalog DIR
```

`filestore link` reads a link statement (doc/API.md, "Link statements")
on standard input. An accepted statement is printed as JSON; a rejected
one records nothing, and every failing line is listed, with exit status 1.

`--extractor thumbnail` (Verify only) also makes a thumbnail of every image,
PDF, and audio or video file read, if it has none yet;
`--extractor 'thumbnail={"size":128}'` chooses another size than 256 pixels.
Through the API, a Verify request names it in `extractors` (doc/API.md).

`--manifest` (Verify only) makes the files named **manifests**
(doc/API.md, "Manifests"), as *Treat as manifest…* does in the UI: their
content is rendered as JSON records, kept in the catalog and queryable
through the API and the Manifests tab, and link statements can then say
which records describe which files. `--manifest jsonl` takes
a JSON Lines file as one record per line, `--manifest json` a JSON
document as one record. Any other format needs a converter, a Python
script with PEP 723 inline metadata that reads the file from descriptor 3
and prints JSON Lines; register it once, then name it:

```sh
filestore converter add --catalog DIR --name ia-files --version 2 < examples/converters/ia_files.py
filestore scan --catalog DIR verify mirror/crab/crab_files.xml --manifest converter:ia-files@2
```

A rendering that fails leaves an ordinary file and says why after the
counts. `examples/converters/ia_files.py` renders an Archive.org
`_files.xml`, one record per file. Three things to know about converters:

* `uv` runs them without its configuration files, yours included
  (`~/.config/uv/uv.toml`). Its environment variables do reach it: give
  `filestore` `UV_INDEX_URL`, `UV_OFFLINE`, `HTTPS_PROXY`, and the like
  for an index, offline mode, or a proxy. `UV_NO_CACHE` is not
  supported: converters then fail, as they run only in the environment
  `uv sync` keeps for them.
* The Python version is not part of a converter's identity, nor are its
  dependencies: pin both in the script's metadata (`requires-python`,
  `dependencies`), as the example does, so that it renders the same
  records everywhere.
* `uv` keeps one environment per catalog and converter version under
  `~/.cache/uv/environments-v2/` (or `$UV_CACHE_DIR/environments-v2/`),
  named after the converter. Filestore never removes them; removing them
  is safe: the next run makes the environment again, from uv's cache or
  the network.

For UI development, run `npm run dev` in `web/`. It proxies `/api` to a
server on the default port. The UI keeps the token per origin, and the
dev server is another origin: open it once with the token in the
fragment, for example `http://localhost:5173/#token=<token>` with the
address Vite prints. `filestore serve --web DIR` serves the UI from `DIR`
instead of the embedded copy.

## A tour

1. **Suggestions → Accept: inventory.** Inventory lists every directory and
   records names, inodes, sizes, and timestamps. It reads no content, so
   every file is *unidentified*.
2. **Browse → Verify.** Every file is fully read and hashed. Each distinct
   content becomes a Blob with a random public ID (`blob_…`), and identical
   files share one Blob. While a scan runs it owns the catalog: the busy bar
   shows progress, and other views wait, keeping their last data on screen.
3. **Change things outside Filestore**, then **Inventory** again:
   * Touch, chmod, or edit a file in place: it becomes **modified?**, because
     metadata differs from the read that established its content. Metadata
     alone is not proof.
   * Append to a file: its size differs, and the advisors suggest Verify.
   * Rename or move a file or directory: the old path is **gone** (see the
     *history* checkbox) and the new path is *unidentified*. A *possible
     moves* suggestion cites the shared inode; nothing transfers until you
     verify.
   * Replace a file atomically, as editors do: a new occurrence begins (new
     inode), and the occurrence history in the detail pane shows both.
   * Delete a file: it is gone from the current view. Its Blob stays in
     **Blobs → no current location**.
4. **Check.** Files up to 1 MiB are fully re-read. Larger files are sampled
   and compared against their last verified content: a match makes them
   **plausible**, a difference makes them **changed**. An edit outside the
   sampled blocks goes unnoticed; that blind spot is by design.
5. **Verify a changed file.** A *semantic proposal* appears: record the old
   and new content as revisions of one Lineage. **Review…** lets you edit the
   title and labels before accepting. The *name-sequence* advisor proposes
   Lineages for files whose names differ only in numbers or dates (try
   *Agner Fog* or *AMD64 … Volume 3* in the test corpus).
6. **Tag.** Select verified files (shift-click selects a range), then
   **Tag…**. Tags attach to content, so every copy shares them. Each
   hierarchy holds at most one tag per target. Unverified files cannot be
   tagged.
7. **Thumbnails.** Tick *with thumbnails* beside **Verify** (the browser
   remembers it) and verify a directory of images, PDFs, or audio and
   video files. The detail pane and the Blob panel show each file's
   thumbnail, and the *thumbnail column* checkbox adds them to the list.
   Content verified without thumbnails later gets a suggestion to make
   them. In the Blob panel, **Use another Blob's thumbnail…** shows the
   picture of other content instead, for example a cover image for a
   video, wherever this content is; **Clear** undoes it.
8. **Bundles.** Verify a directory whose layout must not change, a
   mirrored item or a release, and choose **Declare bundle…** in Browse:
   it says how many files the bundle will hold and which would not
   resolve, and offers a Verify first when some would not. The
   **Bundles** tab shows each bundle where it was declared and checked,
   with the latest state (*intact*, *plausibly intact*, *damaged*,
   *unresolved*) and the report of every path. Move the directory and use
   **Check at…** to check it at its new place. After an edit, a
   suggestion proposes checking the bundle again; a damaged bundle is
   counted on the tab. A check made at the wrong directory can be
   dismissed there (**Dismiss…**), and undone. **Withdraw…** ends a
   bundle; it stays in history.
9. **Manifests: an Archive.org item** (DESIGN.md §12.4). Put an item
   downloaded from Archive.org, such as `mirror/crab` with its
   `crab_files.xml`, under the root, Verify it, and **Declare bundle…**
   to freeze its layout right away. Register the example converter:
   **Manifests → Converters → Register converter…**, name `ia-files`,
   version `2`, and the file `examples/converters/ia_files.py`; its script
   is shown with line numbers. Select `crab_files.xml` in Browse and
   choose **Treat as manifest…** with `ia-files 2`: a Verify renders the
   file list as one record per file (the first run installs the
   converter's dependencies), and the scan's view shows the manifest it
   made, or why the converter failed, with the end of its standard error.
   In **Manifests**, page through the records, filter them by a JSON
   path (`$.source` equal to `"derivative"`) or by text, and open one
   pretty-printed. **Link files…** takes `$.name` as each record's path
   relative to the item's directory and previews which records name a
   file that resolves; tick *Declare the layout as a bundle too*, and the
   new bundle names the manifest and replaces the one declared before.
   Each file's pane, its Blob, and the bundle's lines now show the
   record that describes it. The item's metadata, `crab_meta.xml`, is
   one record about every file: render it with a converter of its own,
   and **Link files…** with *the manifest as a whole describes the files
   below the base* links each file to it. Sidecars work the same way with the built-in
   `json` and `jsonl`: select `a.info.json`, `b.json`, … in Browse and
   **Treat as manifests…** with `json`; then a suggestion proposes
   linking each sidecar to the file beside it (`a.mp4`, `b.mp4`), and
   **Accept** records one statement each.
10. **Restore.** Replace the root directory with a copy (for example
   `mv root root.old && cp -a root.old root`). The next scan fails with
   *root replaced* rather than reporting everything deleted. **Review
   adoption…** starts a new identity epoch. **Check** then recovers content
   identity by path (verified for small files, plausible for large ones), and
   Verify recovers Blob IDs with their tags and revisions.

Every scan, attempt, and decision is retained. **Scans** shows each scan's
targets, results, gaps, diagnostics, and the accepted proposal it came from.
**History** lists every semantic change with before and after values.

## What is implemented

| Design area | Status |
| --- | --- |
| Inventory / Verify / Check over files, directories (with depth), or the root (§5) | ✔ |
| `openat2`-constrained resolution, no symlink following, no mount crossing (§3.4) | ✔ |
| Fresh *opened* observation per open; trigger kept separately (§3.5) | ✔ |
| Handle stability checks, one retry, independent content and location outcomes (§3.4) | ✔ |
| Blob admission by BLAKE3 digest, random public IDs, digests kept private (§4) | ✔ |
| Sample baselines and Check with full-read fallback (§6) | ✔, simplified policy (below) |
| Separate attempt/result rows, closure and immutability enforced by triggers (§9.4) | ✔ |
| Atomic publication; crash recovery as *abandoned* (§9.2) | ✔ |
| Occurrence projection: continuity by inode within an epoch, listing coverage and staleness, contradictions, last-known evidence (§7) | ✔, rebuildable (`filestore rebuild`) |
| Identity epochs from the filesystem context; root replacement detection (§3.3) | ✔, adoption without a comparison report |
| Advisors with evidence, uncertainty, provenance on acceptance, stale-proposal rejection (§10) | ✔ |
| Idempotent command acceptance (§10.1) | ✔, client request IDs only |
| Exclusive tag hierarchies on Blobs, Lineages, and revisions; Lineages with revision DAGs; operation log (§11) | ✔ |
| Extractors (§4.2) | `sniff` (format detection) on every full read; `thumbnail` when a Verify names it: ImageMagick, `pdftoppm`, or `ffmpeg` on the open file, stored under `<catalog>/artifacts/`, shown in Browse and the Blob panel, and proposed by an advisor for content without one |
| Thumbnail override (§11) | ✔; an override to a Blob without a thumbnail is refused (Q18) |
| Verification horizon (§6.4) | setting plus *overdue* status and advisor; no score |
| Link statements and bundles (§12.2–12.3) | ✔: statements declaring bundles through the API, the UI (from a directory), or `filestore link`, path resolution from verified evidence, replacement and withdrawal, bundle checks (*intact*, *plausibly intact*, *damaged*, *unresolved*) at any base, a Bundles tab, links shown on files and Blobs, and an advisor that proposes checking a bundle again; statements that name a manifest, with `record` and `entry`, through the API, `filestore link`, and the UI (a manifest's records linked to the files they name, or one file to a record), with each link's record and value shown |
| A file target's comparison Blob (§6.1) | ✔ |
| Manifests and converters (§12.1) | ✔: `json` and `jsonl`, converters registered as scripts and run with `uv`, a Verify that marks a file target as a manifest (*Treat as manifest…* in the UI), records read and filtered through the API and a Manifests tab, files linked to records from the UI (*Link files…*), and an advisor that links sidecars to the files beside them |
| Candidate bindings and the restore comparison report (§3.3) | ✘; the classification it needs is built for bundles |

## Where the prototype departs from the design

The summary below is expanded in [doc/IMPLEMENTATION.md](doc/IMPLEMENTATION.md),
which covers every deviation and the edge cases the design does not address,
with their effect on use cases and operation. Planned features (tag search
and the restore report) and the recipe for new extractors are in
[doc/PLANS.md](doc/PLANS.md).

* **Sampling (§6.3).** Instead of a logarithmic byte budget with Floyd
  selection from a BLAKE3 stream, Check samples a fixed 16 blocks of 64 KiB,
  evenly spaced and always including the first and last block. Files of at
  most 16 blocks (1 MiB) are fully read instead. That caps a sampled Check at
  1 MiB and 16 seeks per file, independent of size; the policy is versioned
  and encoded in each baseline. See `crates/filestore/src/sample.rs`.
* **Schema (§13).** Flatter than the provisional schema. A scan row is both
  request and session (one session per request, Q15). Root bindings and
  activations are reduced to identity epochs, and adoption appends a new
  epoch. Extractor runs are folded into `derived_metadata` and the scan's
  recorded policy, and large outputs are files beside the database; a
  manifest records its identity, kind included, on its own row.
  Assignments live in one `tag_assignments` table. Semantic changes are
  stored as JSON on `semantic_ops`. Occurrences are a materialized
  projection table, not a cache keyed by query. Public IDs are 128 random
  bits.
* **Process model (Q16).** One process holds an exclusive `flock` on the
  catalog. Inside it, one worker thread owns the SQLite connection and runs
  every query, semantic operation, and scan in FIFO order. That is how a
  scan gets exclusive access. Progress and cancellation flags are shared
  memory and never touch the database.
* **Command acceptance (§10.1).** The client sends a unique request ID with
  each mutation. A retry with the same ID and payload returns the recorded
  result, and reusing an ID for different content is rejected. There is no
  server-issued witness.
* **Location checks.** The whole path is re-resolved from the root handle with
  `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV`, and the device
  and inode of the final object are compared. Ancestors are not checked one
  by one, and inode generation numbers are not recorded.
* **Listing freshness (§7.2).** A directory's listing becomes *stale* when a
  later observation of that directory shows a different mtime or ctime from
  its last complete listing.
* **User cancellation** publishes the completed part of a scan as
  `finished_with_gaps`, with a `cancelled` gap.
* **Restore.** There is no candidate scan or exception report: adoption is an
  explicit decision. Afterwards, Check compares each path with the last
  content verified at that path, in any epoch.
* **Suggestions** are computed on demand. Dismissal lasts for the browser
  session only.

## Layout

```
crates/filestore/          synchronous core: catalog, scanner, projection, queries, advisors, semantics
  src/schema.sql           SQLite schema with closure and immutability triggers
  tests/                   scanner, projection, advisor, semantic, regression, and known-limitation tests
crates/filestore-server/   `filestore` binary: CLI, Axum API, single worker thread
web/                       Vite + React + TypeScript UI (built into web/dist, embedded by release builds)
examples/converters/       converter scripts: ia_files.py renders an Archive.org file list
doc/DESIGN.md              the design (proposal); OPEN_QUESTIONS.md and IDEAS.md beside it
doc/IMPLEMENTATION.md      deviations, edge cases, and design decisions of this prototype
doc/API.md                 HTTP API reference with curl examples
doc/PLANS.md               scope, ordered plans (what is done, then tag search); extractor recipe
doc/SCHEMA.dot             implemented schema, generated by doc/schema_dot.py
AGENTS.md                  guidance for coding agents: commands, invariants, conventions
```

`cargo test` runs the unit and integration tests. They build real
directory trees under `.local/test-tmp/`.
