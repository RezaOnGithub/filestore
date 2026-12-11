# Filestore HTTP API

`filestore serve` offers the JSON API that its web UI uses, under `/api`.
This document describes every route, so that other tools can use it too.
The shapes come from the Rust types that the server serializes
(`crates/filestore-server/src/api.rs` and `worker.rs`; `query.rs`,
`scan.rs`, `advise.rs`, and `semantic.rs` in `crates/filestore/src/`) and
were checked against a running server. "§" refers to a section of
[DESIGN.md](DESIGN.md); [IMPLEMENTATION.md](IMPLEMENTATION.md) explains the
model behind the fields.

The prototype makes no compatibility promise: fields and routes may change
with it. Anyone who changes a route or a serialized type updates this
document in the same change.

Contents: [Conventions](#conventions) · [Common objects](#common-objects) ·
[Enumerations](#enumerations) · [Routes](#routes) ·
[Worked examples](#worked-examples)

## Conventions

### Base URL

`http://127.0.0.1:7878` unless `serve --listen` says otherwise. Every route
below is relative to it. There is no TLS; the server is meant to be reached
from the same machine.

### Authentication

Every request under `/api` must carry the access token as
`Authorization: Bearer <token>`, `/api/status` included. Without it the
answer is 401 with the [error shape](#errors) and
`WWW-Authenticate: Bearer`. The web UI's static files (`/`, `/assets/…`)
need no token.

* **The token** is 64 lowercase hex characters (256 random bits). `serve`
  creates it on first start in `<catalog>/token`, readable only by its
  owner (mode 0600), with no trailing newline, and reuses it on every later
  start. Deleting the file makes the next start create a new token, which
  invalidates the old one. If the file is a symbolic link, is not a
  regular file, has any group or other permission bit set, or does not
  hold a valid token, `serve` refuses to start and says to delete it. The
  other subcommands neither need nor create it.
* **Tools** read `<catalog>/token` and send `Authorization: Bearer <token>`
  (the scheme is case-insensitive).
* **The web UI.** `serve` prints `http://<listen>/#token=<token>`; the
  fragment is not sent to the server. The UI removes the token from the
  address bar, tries it with `GET /api/status`, and only if the server
  accepts it keeps it in the browser's `localStorage` for that origin
  (scheme, host, and port), replacing a stored one; a refused or unusable
  token is dropped and the stored one kept. It sends the stored token as
  a bearer header with every request, so later loads of the plain address
  work too.
* **Nothing else authenticates.** No cookie is set or accepted: a `Cookie`
  header holding the token is still 401. Tokens are compared in constant
  time. The server does not check `Host`.

The token never appears in served HTML or JavaScript, in logs, or in an
API response. Every response of the UI carries
`Content-Security-Policy: frame-ancestors 'none'` and
`X-Frame-Options: DENY`, so no other page can frame it.

What this protects, and its limits:

* **It stops** requests from any other origin in the user's browser
  (other sites, DNS-rebinding host names, pages on other local ports) and
  any local client that cannot read the token. That is the threat it is
  designed for; against other local accounts it is best-effort.
* **The token can be read** from the token file, the startup output of
  `serve`, the browser's storage for the UI's origin, and the browser's
  history, which records the URL originally opened even though the UI
  removes the token from the address bar.
* **Known limit of the prototype.** The token is stable across restarts,
  and an open UI tab keeps polling. A local user who can listen on the
  server's port while `serve` is stopped receives the token from an open
  tab's requests, or can serve their own page under that origin on the
  next visit. Deleting `<catalog>/token` rotates the token at the next
  start.
* **The catalog directory must be private** to its owner: whoever can
  read it reads the catalog itself, without the API. New catalogs are
  created with mode 0700, and opening one that others can access prints
  a warning.

### Requests and responses

* Request bodies are JSON and need `Content-Type: application/json`
  (a `charset` parameter is allowed). At most 2 MiB, but 8 MiB for
  [`POST /api/converters`](#post-apiconverters). The one exception is
  [`POST /api/link-statements`](#post-apilink-statements), whose body is
  JSON Lines, of up to 64 MiB.
* Every successful response is `200 OK` with a JSON body, except an
  [artifact](#get-apiblobsidartifactsname), which is the file itself.
  Mutations that return nothing answer `{}`.
* Do not rely on the order of object keys. Fields documented as nullable
  are present with `null`, never omitted, unless the description says
  "omitted when …".
* Unknown fields in request bodies are ignored. A
  [link statement](#link-statements) is the exception: it is a format of
  its own, which rejects unknown members.

### Errors

Every response under `/api` that is not 2xx has
`Content-Type: application/json` and the body

```json
{"error": "<message>"}
```

The message is meant for people; do not parse it. The one extension of
this shape: the 400 of a rejected
[link statement](#post-apilink-statements) also has `failures`, the
first failing lines as data, and `failures_total`.

| Status | When |
| --- | --- |
| 400 | The request cannot be parsed or has the wrong shape: malformed JSON, a missing field, a wrong type, an unknown enum value, a query parameter that is missing or not of its type, a path parameter that is not of its type. Also a request the catalog rejects as invalid: a path that is not normalized, an empty name, a tag from another hierarchy, a [link statement](#link-statements) that is rejected, … |
| 401 | No valid [token](#authentication). |
| 404 | No such route, or the route exists but the object it names does not (`not found: <id>`). |
| 405 | The route exists but not with this method. The `Allow` header lists the methods it takes. |
| 409 | The request conflicts with the catalog: a reused `request_id` with another payload, a suggestion that is no longer offered or whose statements no longer resolve, a name that is taken, a converter's name and version registered with another script, a root identity with nothing to adopt, a thumbnail override to a Blob without a thumbnail, a check of a bundle that is no longer current, the withdrawal of a superseded statement. Also a request whose work panicked inside the server: the message is `the worker dropped the request`, and the server carries on with the next request. And a request that was still waiting when the server began to stop: the message begins `the server is stopping`; nothing was done, so send it again once the server has restarted. |
| 413 | The body is larger than 2 MiB, 8 MiB for a converter, or 64 MiB for a link statement. |
| 415 | A route that takes a body got no `Content-Type` or one that is not JSON (JSON Lines for `POST /api/link-statements`). |
| 500 | A database or I/O failure inside the server. |

### Paths

A path is root-relative: `""` is the root, components are separated by `/`,
and there is no leading or trailing `/`, no empty, `.`, or `..` component,
and no NUL. Any other path is rejected with 400.

File names are byte strings, so the API uses a lossless text form for them
(`pathenc.rs`): valid UTF-8 stays as it is, except that `%` is written
`%25`; each byte that is not part of valid UTF-8 is written `%XX` with
uppercase hex. A file named `50%.txt` is `50%25.txt`; a name holding the
byte `0xFF` followed by `a` is `%FFa`. Every path in a response uses this
form, and every path in a request must.

In a query string the text form is URL-encoded once more: `50%25.txt` is
sent as `path=50%2525.txt`. `curl -G --data-urlencode "path=…"` does that.

### Identifiers

* **Public IDs** are 128 random bits in lowercase base32 after a type
  prefix: `blob_`, `scan_`, `lin_` (Lineage), `rev_` (revision), `tag_`,
  `hier_` (tag hierarchy), `op_` (semantic operation), `stmt_` (link
  statement), `manifest_`, `epoch_`, `archive_`. They reveal nothing
  about content. A converter has none: its name and version name it.
* **Scans** are addressed in routes by their numeric `id`, the scan
  sequence, which also orders them; `public_id` (`scan_…`) is informative.
* **Suggestion IDs** are `sug_` and 20 hex characters, derived from the
  advisor and its proposed action. A suggestion keeps its ID while it
  proposes the same action.
* **Epochs** appear in entries as a number (`epoch`), the same number as
  `info.epoch.number`.
* **Publication sequence** (`publication_seq`, `last_seen_seq`,
  `listing.scan_seq`): the order in which scans were published.

### Times and sizes

Times are integers, milliseconds since the Unix epoch (UTC). Sizes are
integers in bytes. Day counts are integers.

### List limits

Lists are cut at a fixed length. Only [manifests](#get-apimanifests) and a
manifest's [records](#get-apimanifestsidrecords) come in pages.

| Route | Limit | Order |
| --- | --- | --- |
| `GET /api/dir` | 20,000 entries (`truncated` says so); 20,000 history entries | by name (bytewise) |
| `GET /api/tree` | 20,000 | by name |
| `GET /api/search` | 500 | by path |
| `GET /api/blobs` | 2,000 | newest first |
| `GET /api/scans` | 500 | newest first |
| `GET /api/scans/{id}` | 1,000 diagnostics (`diagnostics_total` counts all), 1,000 manifests (`manifests_total`) | as recorded |
| `GET /api/location` | 200 occurrences, 300 events, 20 same-inode paths | newest first |
| `GET /api/blobs/{id}` | 500 occurrences | current first, then by path |
| `GET /api/history` | 500 | newest first |
| `GET /api/files` | 100,000 files, or `limit` (`truncated` says so); 1,000 directories (`incomplete_total` counts all) | by path (bytewise) |
| `GET /api/manifests` | a page of `limit` (at most 2,000, the default; `total` counts all that match) | newest first |
| `GET /api/manifests/{id}/records` | a page of `limit` (at most 1,000; `total` counts all that match); 100 links per record and to the manifest as a whole (`links_total`, `links_to_manifest_total`) | by ordinal; links by statement and line |
| Suggestions | 200 evidence items each (`evidence_total` counts all) | |

Link statements, their lines and links, and bundle checks and their
reports are not cut.

### Request IDs and retries

Eight mutations accept an optional `request_id` (any non-empty string; a
UUID is a good choice): `POST /api/scans`,
`POST /api/suggestions/{id}/accept`, `POST /api/lineages`,
`POST /api/lineages/{id}/revisions`,
`POST /api/link-statements/{id}/dismiss`,
`POST /api/link-statements/{id}/undo-dismiss`, `POST /api/converters`,
and `POST /api/link-statements`, which takes it as a query parameter
because its body is the statement.
The first successful request records its result together with the
operation, atomically. Then:

* A retry with the same `request_id` and the same payload returns the
  recorded result and does nothing else. This makes a retry after a lost
  response safe: send the same ID again.
* The same `request_id` with a different payload, or on another of these
  routes, is 409.
* A request that failed records nothing; its retry runs anew.
* An empty `request_id` counts as none. Records are kept forever.

The payload compared is what the request asks for: the body without
`request_id`, plus the ID in the path for `/accept`, `/revisions`,
`/dismiss`, and `/undo-dismiss`; for
`POST /api/lineages`, `modifications` is not compared; for
`POST /api/link-statements`, the body's text, byte for byte. Other
mutations take no `request_id`; they are idempotent or protected by unique
names (IMPLEMENTATION.md 1.12).

### Polling and `data_version`

`GET /api/status` returns `data_version`, which increases whenever
catalog data changes: a scan queued, published, or closed, a semantic
operation, a setting. Poll it (the UI does every 1.5 s, every 0.4 s during a scan) and
refetch views when it changes. It starts at 1 when the server starts, so
compare it for inequality, not order.

### Requests while a scan runs

One worker thread runs every request that touches the catalog, scans
included, one at a time in arrival order. A scan therefore has the catalog
to itself, and any other request waits, without a server-side timeout,
until everything ahead of it is done: the running scan and any scans
queued before the request arrived. Clients should allow long timeouts or
avoid such requests while `status.busy` is set.

Two routes never wait: `GET /api/status` and
`POST /api/scans/{id}/cancel`.

A read (a `GET`) whose client closes the connection before the worker
reaches it is not run: nobody is waiting for its answer. A mutation
still runs, so that one sent with a `request_id` and abandoned can be
retried and gets its result.

### Content digests

The catalog identifies content by BLAKE3 digests and sample tokens, but no
response ever contains them (AGENTS.md invariant 6). Content is named only
by public Blob IDs. Sampling-policy names such as
`filestore-sample/1;block=65536;count=16` are not digests, nor are the 16
hex digits in an artifact's name, which hash the extractor's version and
settings. The catalog also keeps a BLAKE3 hash of each artifact, to notice
when a re-run would produce a different one; it is a fingerprint of the
content, like the thumbnail itself, and no response contains it. Nor does
any response contain the hash it keeps of each [manifest](#manifests)'s
records, for the same purpose.

## Common objects

Types are written as in TypeScript: `string | null` may be null, `T[]` is
an array.

### Target

A scan target, in requests and responses.

| Field | Type | |
| --- | --- | --- |
| `path` | string | A [path](#paths). |
| `kind` | `"dir"` \| `"file"` | Required. `"dir"` for the root. |
| `depth` | integer ≥ 0 \| null | `"dir"` only; optional. Descendant-directory levels to enter: `0` lists the directory and handles its own files; absent or `null` is unlimited. Omitted in responses when unlimited. A `"file"` target with a depth is rejected. |
| `compare_blob` | string \| null | `"file"` targets of a `check` or `verify` only; optional. A Blob ID to compare the file with instead of the usual one; see below. Omitted in responses when absent. |
| `manifests` | object[] | `"file"` targets of a `verify` only; optional. Renderings that make the file a [manifest](#manifests): each `{"extractor": "json" \| "jsonl"}` or `{"converter": name, "version": version, "config": object}`. Omitted in responses when empty. |

The server normalizes targets: it re-encodes paths, drops duplicates and
targets covered by another target, and sorts them. A file target with
`compare_blob` or `manifests` is kept even when a directory target covers
it, and a plain target for the same file merges into it; two targets for
one file ask for the renderings of both. Scan views show the normalized
list, each rendering with its `config` (`{}` when absent), sorted, each
once.

**Comparing with a named Blob** (DESIGN.md §6.1). Usually a `check`
compares a file with the content last verified at its path. `compare_blob`
names the Blob to test instead, for example the Blob that disappeared from
another path after a suspected move. It selects what to test and asserts
nothing about the file:

* A `check` compares the sizes, and samples a file over 1 MiB against the
  Blob's baseline: a match makes the file `plausible` with that Blob, a
  mismatch rules the Blob out (`changed`). It reads a file of up to 1 MiB
  in full, and a `verify` reads every file in full: the read recognizes
  what the file holds, whichever Blob was named.
* A comparison never displaces a file's evidence about another Blob: a
  match leaves an unmodified `verified` file verified, a mismatch is only
  recorded as the file's `check` while its `blob` and `status` stay, and
  a `changed` file stays `changed`, with the Blob it ruled out, until a
  `verify`, whatever a comparison with another Blob finds.
* No Blob that is already ruled out at the file is sampled there,
  requested or not. Until the file's next full read, that is every Blob
  that a comparison has ruled out there, and, once a full read has
  recognized A there, every Blob but A, whatever happens to the file's
  metadata meanwhile. So a file rewritten in place to X after a full read
  found A is not made `plausible` X by a `check`, and a
  [bundle check](#checking-a-bundle) counts it as `changed` until a
  `verify` (OPEN_QUESTIONS.md Q19). The usual `check` of a modified `verified` file
  compares it with its own Blob, as always.
* A ruled-out Blob that is requested is still compared by size, which
  costs nothing and is conclusive: a differing size is a `size_mismatch`
  as always. Otherwise a file up to 1 MiB is read in full, and a larger
  one gets `no_baseline`, the read recording that the Blob was already
  ruled out there, so a bundle check counts the path as `changed`; only
  a full read re-establishes the content. The usual target of a
  `changed` file up to 1 MiB is read in full by the next `check`,
  whatever its size.
* The read records the Blob and that it was requested; the events of
  [`GET /api/location`](#get-apilocation) say so ("against the requested
  `blob_…`", or for a full read whether it is "the requested" Blob), and
  for a Blob already ruled out there "against `blob_…`, already ruled out
  here".

### Entry

One occurrence of a location, as in directory views, search results, and
location detail.

| Field | Type | |
| --- | --- | --- |
| `path` | string | |
| `name` | string | Last component; `""` for the root. |
| `kind` | `"file"` \| `"dir"` \| `"symlink"` \| `"other"` \| null | null when the entry was listed but its metadata could not be read. |
| `status` | string | One of the [entry statuses](#entry-statuses). |
| `present` | boolean | Current: not ended, and in the active epoch. |
| `epoch` | integer | Identity epoch number. |
| `ino` | integer \| null | Inode number. |
| `size` | integer \| null | Last observed size. |
| `mtime_ms` | integer \| null | Last observed modification time. |
| `first_seen_at`, `last_seen_at` | integer | Times of the first and last observation. |
| `last_seen_seq` | integer | Publication sequence of the last observation. |
| `ended_at` | integer \| null | When the occurrence ended. |
| `end_reason` | string \| null | One of the [end reasons](#end-reasons). |
| `boundary` | boolean | A directory on another filesystem; not entered. |
| `meta_issue` | string \| null | Why the metadata of a listed entry could not be read. |
| `blob` | string \| null | The Blob the content evidence is about: verified or plausible (`verified`, `modified`, `plausible`), or ruled out (`changed`); null while unidentified. |
| `blob_size` | integer \| null | Size of `blob`. |
| `content_at` | integer \| null | Time of the read behind the content evidence. |
| `modified` | `"size"` \| `"mtime"` \| `"ctime"` \| null | Files with verified or plausible content only: the first of these that differs from the read behind the evidence. |
| `verified_blob` | string \| null | Blob of the last full verification of this occurrence. |
| `verified_at` | integer \| null | Time of that verification. |
| `overdue` | boolean | Verified longer ago than the verification horizon. |
| `check` | object \| null | Latest comparison: `{result, at, blob}`, `result` one of the [check results](#check-results), `blob` the Blob compared against or null. |
| `prev_blob` | string \| null | Last Blob verified at this path before this occurrence began. |
| `issue` | object \| null | Latest unresolved failure: `{code, detail, at}`; `code` one of the [issue codes](#issue-codes), `detail` a message or null, `at` a time or null. |
| `listing` | object \| null | Directories only: `{listed_at, scan_seq, entries, stale, issue}`. The last complete listing: its time, publication sequence, and entry count (null if never listed); `stale` when the directory changed since; `issue` `{code, detail: null, at}` for a later listing that failed, where `code` is a message, not a code. |
| `format` | string \| null | Format of `blob` from the `sniff` extractor: `text`, `pdf 1.7`, `png 640×480`, … |
| `thumbnail` | [Thumbnail](#thumbnail) \| null | The thumbnail shown for `blob`: its own, or that of the Blob its thumbnail override names. Like `format`, it describes this file only when `status` is `verified`. |
| `tags` | Assignment[] | Tags of `blob`. They describe this file only when `status` is `verified`. |
| `lineages` | integer | Live Lineages with a live revision of `blob`. |
| `subtree` | Counts \| null | Directories in `GET /api/dir`: counts over their current descendants. Null elsewhere. |

### Thumbnail

What a view shows as a Blob's thumbnail, in [Entry](#entry) and
[Blob detail](#get-apiblobsid). Fetch it as
`/api/blobs/{blob}/artifacts/{name}`.

| Field | Type | |
| --- | --- | --- |
| `blob` | string | The Blob whose artifact it is: the Blob itself, or, when `override` is set, the Blob that its thumbnail override names. |
| `name` | string | The artifact's name. |
| `override` | boolean | It comes from a thumbnail override. |

A Blob's own thumbnail is that of its most recent
[`thumbnail`](#extractors) result under the default settings
(`{"size": 256}`), or, if it has none, of its most recent result under
any settings; a request with another size thus changes no view of Blobs
that have a default-size thumbnail. It has none if there is no result, or
the chosen one has no image. A
[thumbnail override](#put-apiblobsidthumbnail-override) (DESIGN.md §11)
says that Blob X shows Blob Y's thumbnail: views of X show Y's own
thumbnail, never what Y's own override names, and X's own while Y has
none. The override belongs to the content, so every occurrence of X
shows it, also after Y's files have left the tree: the artifact is in the
catalog. A view whose Blob has neither has `thumbnail` null.

### Counts

Counts over the current descendants of a directory (not the directory
itself): `files`, `bytes` (their sizes), `verified`, `modified`,
`plausible`, `changed`, `unidentified` (files by status), `issues` (files
with an issue), `overdue`, `dirs`, `dirs_unlisted`, `dirs_stale`,
`dirs_issue` (directories with a listing issue), `boundaries`, and `other`
(symlinks, other types, and entries without metadata). All integers.

### Assignment

A tag selected for a target: `{hierarchy, hierarchy_name, tag, tag_path}`,
the IDs and names of the hierarchy and tag; `tag_path` is the tag's path
within its hierarchy, names joined with `/`.

### RevisionRef

`{revision, label, lineage, lineage_title}`: a live revision of a Blob in
a live Lineage; `label` may be null.

### Progress

The running scan, in `status.busy`.

| Field | Type | |
| --- | --- | --- |
| `scan_id` | integer | |
| `operation` | operation \| null | null for a moment while the scan starts. |
| `started_at` | integer | |
| `dirs_listed`, `entries_seen`, `files_read`, `bytes_read`, `problems` | integer | So far. `problems` counts gaps. |
| `current` | string | What it is working on, for display. |

### Scan summary

`summary` of a scan, and of `status.last_scan`. Null while the scan has not
closed, and for a queued scan cancelled before it started or a scan
recorded as abandoned. A scan that failed fatally has only
`{"fatal": "<code>"}` with a [fatal code](#fatal-codes); its `error` says
why. Otherwise, a scan that failed on an integrity error included, it is:

| Field | Type | |
| --- | --- | --- |
| `counts` | object | Integers: `dirs_listed`, `listing_failures`, `listing_retries`, `entries`, `files_verified` (full reads that recognized content), `blobs_new`, `blobs_recognized`, `sample_match`, `sample_mismatch`, `size_mismatch`, `no_baseline`, `unreadable`, `unstable`, `not_regular`, `integrity_errors`, `location_unconfirmed`, `read_retries`, `bytes_read`, `boundaries`, `symlinks`, `other_types`, `extractor_runs` (runs of requested extractors such as `thumbnail` and of converters; content that already has a result for the extractor is skipped and not counted), `extractor_failures` (of those, and of the renderings by `json` and `jsonl`, the ones that produced nothing; each has a diagnostic), `manifests` (manifests stored: renderings of content that had none under that identity). |
| `gaps` | integer | Number of gaps. |
| `gaps_by_code` | object | [Gap code](#gap-codes) → count. |
| `targets` | object[] | Per requested target: its `path`, `kind`, `depth` (omitted when unlimited), `status` (a [target status](#target-statuses)), and `reason` (omitted unless the target failed or was not started). |
| `cancelled` | boolean | The scan noticed a cancellation and stopped early (see [cancel](#post-apiscansidcancel)). |

### Scan

A scan request and its execution (`GET /api/scans`).

| Field | Type | |
| --- | --- | --- |
| `id` | integer | Scan sequence; use it in routes. |
| `public_id` | string | `scan_…` |
| `operation` | operation | |
| `targets` | Target[] | Normalized. |
| `extractors` | object[] | The [extractors](#extractors) the request named, `{name, config}`, with `config` the canonical JSON text of the settings; `[]` when it named none. |
| `state` | `"queued"` \| `"running"` \| `"closed"` | |
| `outcome` | string \| null | A [scan outcome](#scan-states-and-outcomes) once closed. |
| `requested_at` | integer | |
| `started_at`, `finished_at` | integer \| null | |
| `publication_seq` | integer \| null | Set when the scan was published (`succeeded` or `finished_with_gaps`). |
| `summary` | object \| null | The [scan summary](#scan-summary). |
| `policy` | object \| null | Set when it started: `retry_limit` (integer), `sampling` (policy name or null for Inventory), `extractors` (null for Inventory), `manifests`, `boundaries` (a sentence). `extractors` lists the extractors that ran on the scan's full reads, the default ones and those the request named, as `{name, version, config}`: the identity under which their results are stored, `config` being canonical JSON text. `manifests` lists the renderings its targets ask for, each once, as the identity of the [manifests](#manifests) they make: `{kind, name, version, config}`. |
| `error` | string \| null | Why it failed, was cancelled before it started, or was abandoned. |
| `scanner_version` | string \| null | |
| `advisor` | string \| null | The advisor whose accepted suggestion requested the scan. |
| `suggestion` | string \| null | That suggestion's title (not its ID). |
| `bundle` | string \| null | The bundle (`stmt_…`) the request [checks](#checking-a-bundle) at its one target. |

### Suggestion

| Field | Type | |
| --- | --- | --- |
| `id` | string | `sug_…` |
| `advisor` | string | One of the [advisors](#advisors). |
| `advisor_version` | integer | |
| `priority` | integer | Lower comes first; the list is sorted by it. |
| `title`, `reason`, `uncertainty`, `resolves` | string | Sentences for people. |
| `action` | object | One of the [actions](#suggestion-actions). |
| `evidence` | object[] | `{path, detail}`, at most 200. |
| `evidence_total` | integer | All evidence items. |
| `input_seq` | integer | Publication sequence the suggestion was computed from. |

### Statement

A [link statement](#link-statements), as listed.

| Field | Type | |
| --- | --- | --- |
| `id` | string | `stmt_…` |
| `bundle` | boolean | It declares a bundle. |
| `manifest` | string \| null | The [manifest](#manifest) it is about; null for a bundle that names none. |
| `submitter` | object | `{name, version, configuration}`, strings, as the header gave them. |
| `base` | string \| null | The header's `base`. For a bundle, where it was when it was declared. |
| `observed_since` | integer \| null | The header's `observed_since`. |
| `evaluated_seq` | integer \| null | The publication sequence its `path` lines were resolved against; null when every line named its Blob. |
| `replaces` | string \| null | The statement it superseded. |
| `replaced_by` | string \| null | The statement that superseded it. |
| `status` | string | A [statement status](#statement-statuses). |
| `created_at` | integer | When it was accepted. |
| `withdrawn_at` | integer \| null | |
| `links` | integer | Number of links, one per line after the header. |
| `op` | string | The `submit_link_statement` operation that accepted it, in the [history](#get-apihistory). |
| `checks` | [Bundle check](#bundle-check)[] | A bundle's latest check at each base where it was checked, by base; `[]` for a bundle never checked and for a statement that is not a bundle. |

### Link

A current link of a Blob, in [Blob detail](#get-apiblobsid) and the
[location view](#get-apilocation).

| Field | Type | |
| --- | --- | --- |
| `statement` | string | Its statement, `stmt_…` |
| `bundle`, `manifest`, `submitter`, `base` | | Of the statement, as in [Statement](#statement). |
| `ordinal` | integer | Its line among the statement's links, from 0 (the line after the header). |
| `path` | string \| null | In a bundle, the file's path in the bundle; null otherwise. |
| `role` | string \| null | The line's `role`, stored and shown, never interpreted. |
| `record`, `entry` | integer \| null, string \| null | The line's `record` and `entry` in the statement's manifest, as given: `entry` without `record` is in the manifest's only record. Both null for a link to the manifest as a whole, and in a statement without a manifest. |
| `value` | any \| null | The JSON value the link names in its manifest, as stored (numbers and key order included), so that a view can show it without asking for the record: what `entry` names, a JSON `null` included, or without `entry` the whole record. Null when the link names neither, when the value's JSON text is longer than 4 KiB, and beyond what one response inlines (both `value_omitted`): the values of the first 1,000 links that name a record or an entry, in the order of the response, until 256 KiB of value text; every later one is left out. [`GET /api/manifests/{id}/records`](#get-apimanifestsidrecords) gives them. |
| `value_omitted` | boolean | `value` is left out: too large, or beyond the response's limits. |

### Bundle check

A bundle's state at a base directory, as one scan found it (see
[checking a bundle](#checking-a-bundle)).

| Field | Type | |
| --- | --- | --- |
| `scan` | integer | The scan that checked it. |
| `operation` | `"check"` \| `"verify"` | |
| `base` | string | The base directory. |
| `publication_seq` | integer | The scan's publication. |
| `checked_at` | integer \| null | When the scan finished. |
| `state` | string | A [bundle state](#bundle-states). |
| `counts` | object | Integers: `expected`, `verified_match`, `sample_match`, `changed`, `missing`, `unresolved` (the expected paths by [outcome](#report-outcomes)), and `added`. |
| `dismissed` | boolean | A user [dismissed](#post-apilink-statementsiddismiss) this check: the bundle is not to be shown at `base` while this is its latest check there. |
| `newer_evidence` | boolean | Computed when the check is read, never stored: true when a publication after `publication_seq` changed what the catalog holds about one of the bundle's paths under `base`, in any epoch: a file's occurrence there began or ended, or its type, size, or timestamps, its [status](#entry-statuses) or Blob, the Blobs ruled out there, or its `issue` changed. A later scan that sees the same files with the same metadata and reaches the same conclusions does not set it, whatever kind of scan it is (a Verify of an unchanged tree, another bundle's check of a shared file). The check may then be out of date; this does not say what changed, and the change may be metadata only (a touch, a `chmod`). It does not count paths the bundle does not list, such as an added file, nor a read or listing whose location could not be confirmed at the path. A newer bundle check at the base is the remedy, and its own `newer_evidence` starts false. |

### Manifest

A [manifest](#manifests): a Blob rendered as JSON records, in
[Blob detail](#get-apiblobsid) and the [location view](#get-apilocation).

| Field | Type | |
| --- | --- | --- |
| `id` | string | `manifest_…` |
| `blob` | string | The Blob whose content it renders. |
| `kind` | `"builtin"` \| `"converter"` | Which namespace `name` is in. |
| `name`, `version` | string | The built-in extractor (`json`, `jsonl`, version `1`), or the converter's name and registered version. |
| `config` | string | The canonical configuration, JSON text: `{}` for the built-in extractors. |
| `converter` | object \| null | `{name, version}` when a converter rendered it: [`GET /api/converters/{name}/{version}`](#get-apiconvertersnameversion) has the exact script. |
| `records` | integer | Number of records, ordinals 0 to `records` − 1. |
| `scan` | integer | The scan whose full read rendered it. |
| `created_at` | integer | |
| `paths` | string[] | Current paths where its Blob is verified or plausible, sorted. |

## Enumerations

### Operations

`inventory` (list directories and record metadata; reads no content),
`verify` (read every file fully and identify its content), `check`
(compare files with their last verified content: full reads up to 1 MiB,
samples above). DESIGN.md §5–§6.

### Target kinds

`dir`, `file`.

### Entry statuses

| Status | Applies to | Meaning |
| --- | --- | --- |
| `verified` | file | Fully read at a confirmed location; metadata unchanged since. |
| `modified` | file | Content was established, but size, mtime, or ctime changed since. Not proof of a content change. |
| `plausible` | file | The latest content evidence is a sample match. |
| `changed` | file | The expected Blob was ruled out by a sample or size comparison. |
| `unidentified` | file | Never fully read as this occurrence. |
| `listed` | dir | Completely listed, unchanged since. |
| `stale` | dir | Changed since its last complete listing, or a later listing failed. |
| `unlisted` | dir | Never completely listed. |
| `boundary` | dir | On another filesystem; not entered. |
| `symlink`, `other` | | Not followed or read. |
| `unknown` | | Listed, but metadata could not be read. |
| `gone` | any | Ended (see `end_reason`); history. |
| `previous_epoch` | any | From an earlier identity epoch; history. |
| `formerly_verified` | file | Blob detail only: the location once held this Blob and now holds other content. |

### End reasons

`replaced` (another object with the same kind appeared at the path),
`type_changed`, `continuity_unresolved` (the old or new object's identity
could not be measured), `absent_in_listing` (missing from a complete,
stable listing of its directory), `ancestor_ended`.

### Issue codes

In `Entry.issue.code`: `open_failed`, `unreadable` (a read failed midway),
`unstable` (the file kept changing while read), `integrity_error`,
`location_contradicted`, `location_unresolved`, `location_not_checked`
(what was read could not be confirmed at the path).

### Check results

`sample_match`, `sample_mismatch`, `size_mismatch`, `no_baseline` (nothing
to compare against).

### Scan states and outcomes

States: `queued`, `running`, `closed`. Outcomes of closed scans:

| Outcome | Published | |
| --- | --- | --- |
| `succeeded` | yes | No gaps. |
| `finished_with_gaps` | yes | Some requested work is missing; see `gaps_by_code`. A running scan that notices a cancellation ends this way. |
| `failed` | no | Fatal error or integrity error; see `error`. |
| `cancelled` | no | Cancelled before it started. |
| `abandoned` | no | The server exited while it ran; recorded at the next start. |

#### Target statuses

* `done`: the scanner stopped working on the target and recorded no gap
  while it did.
* `finished_with_gaps`: the same, with at least one gap.
* `failed`: the target itself could not be resolved; see `reason`.
* `not_started`: the scan was cancelled before it began the target.

In a cancelled scan (`summary.cancelled`), the target being worked on
when the cancellation was noticed stopped early, yet reports `done` or
`finished_with_gaps`: the `cancelled` gap belongs to the scan, not to
the target. Only the scan's `cancelled` flag says that its work is
incomplete.

#### Gap codes

`target_unresolved`, `listing_failed`, `listing_unstable`,
`location_unconfirmed`, `descendants_skipped`, `unreadable`, `unstable`,
`not_regular`, `integrity_error`, `cancelled`.

#### Fatal codes

`root_unavailable`, `root_replaced` (at the start of the scan or during
it), `filesystem_context_changed`, `scanner_error`. A scan that finds the
root replaced or on another filesystem when it starts also sets
`info.pending_root_change`; see `POST /api/root/adopt`.

#### Diagnostics

Severity `info`, `warning`, or `error`. Codes: every gap code and fatal
code, plus `listing_retry`, `read_retry`, `entry_metadata_failed`,
`baseline_conflict`, `extractor_output_conflict` (a re-run produced a
different result, or rendered other records as a manifest; the first is
kept), and, as warnings for an extractor that produced nothing for a file,
`extractor_tool_missing` (a program it needs is not installed),
`extractor_timeout` (killed at the deadline), `extractor_failed`, and
`extractor_cancelled` (stopped because the scan was
[cancelled](#post-apiscansidcancel); nothing failed, and the next scan
that asks tries again). A rendering that made no [manifest](#manifests)
says so: `jsonl: no manifest: line 2 is blank`. None of these is a gap:
the file's content result stands.

### Advisors

`first-scan`, `read-failures`, `changed-content`, `modified-files`,
`listing-gaps`, `unidentified-files`, `plausible-only`, `overdue`,
`possible-moves`, `thumbnail-backfill` (a `verify` that names the
`thumbnail` extractor), `bundle-checks` (a `check` or `verify` that
names a bundle; these all propose scans), `lineage-successor`,
`name-sequence` (propose semantic changes), `sidecar-links` (proposes
link statements: a sidecar manifest of one record linked to the file
beside it whose name its name extends, as `x.json`, `x.info.json`, and
`x.mp4.json` extend `x.mp4`). IMPLEMENTATION.md 1.11 describes each.

### Suggestion actions

`action.type` is one of:

* `scan`: `{type, operation, targets, extractors, bundle}`. `extractors`
  are those the scan names besides the default ones, as in
  [`POST /api/scans`](#post-apiscans) but with canonical settings
  (`{"name": "thumbnail", "config": {"size": 256}}`); `[]` for most
  advisors. `bundle` is the bundle (`stmt_…`) a `check` or `verify`
  [checks](#checking-a-bundle) at its one target, as in
  `POST /api/scans`; null for most advisors. Accept it with
  `POST /api/suggestions/{id}/accept`, which queues the scan with them.
* `create_lineage`: `{type, title, revisions}`, where `revisions` are
  `{blob, label, path}` (`label` may be null) in chain order. Accept it by
  creating the Lineage with `POST /api/lineages` and `suggestion` set.
* `add_revision`: `{type, lineage, lineage_title, parent, parent_label,
  revision}`: add `revision` (`{blob, label, path}`) to Lineage `lineage`
  with parent revision `parent`. Accept it with
  `POST /api/lineages/{lineage}/revisions` and `suggestion` set.
* `link_statements`: `{type, statements}`, each
  `{manifest, base, sidecar, path, blob}`: a [link statement](#link-statements)
  that names manifest `manifest`, with `base` as its base and one line,
  `{"path": path}`, which links the file there, holding Blob `blob`, to
  the manifest as a whole; `sidecar` is the name, in `base`, of the file
  that holds the manifest. Accept it with
  `POST /api/suggestions/{id}/accept`, which submits every statement.

### Assignment target kinds

`blob`, `lineage`, `revision`.

### Blob filters

`all` (or empty), `duplicates` (present at two or more paths), `missing`
(present nowhere), `tagged`, `lineage` (a live revision of a live Lineage
holds it).

### Semantic operation kinds

`create_hierarchy`, `create_tag`, `rename_tag`, `assign_tag`,
`create_lineage`, `add_revision`, `update_revision`, `remove_revision`,
`rename_lineage`, `remove_lineage`, `set_thumbnail_override`,
`clear_thumbnail_override`, `adopt_root_identity`,
`submit_link_statement`, `withdraw_link_statement`,
`dismiss_bundle_check`, `undo_bundle_check_dismissal`,
`register_converter`.

### Extractors

An extractor computes derived metadata from the bytes of a full read; its
results appear in [Blob detail](#get-apiblobsid). `sniff` (the format)
runs on every full read and cannot be requested. Others run only during
the full reads of a `verify` request that names them in `extractors`:

* `thumbnail`, settings `{"size": N}` (16 to 1024, default 256): a PNG at
  most `N` pixels wide and high. An image is scaled with ImageMagick, a
  PDF gives its first page through `pdftoppm`, and an audio or video file
  its embedded cover image or else a frame of its video, through `ffmpeg`.
  Audio without a cover gives a result without an image
  (`{"source": "none", …}`). Formats are those `sniff` recognizes; for
  other content the extractor does not run. Content that already has a
  thumbnail under the same identity is skipped. A missing tool, a failure,
  or a run longer than 30 s gives a [diagnostic](#diagnostics) and no
  result.

`json` and `jsonl` are not named in `extractors`: they render a file as a
[manifest](#manifests), which a file target asks for in `manifests`.

### Cancellation results

`running`, `queued`, `not_found`.

### Statement statuses

`current` (neither superseded nor withdrawn: its links count), `superseded`
(another statement replaced it), `withdrawn`.

### Statement failure reasons

Why a line of a rejected [link statement](#link-statements) failed:
`invalid` (the format or a rule; the message says which), `unknown_blob`,
`unknown_manifest`, `unknown_record` (the manifest has no such record),
`entry_unresolved` (`entry` names nothing in the record),
`unknown_statement` (`replaces` names none), `not_current` (`replaces`
names a superseded or withdrawn statement), and the reasons a `path` line
does not [resolve](#naming-a-file-by-path): `location_unknown`,
`occurrence_unidentified`, `modified_since_verification`,
`content_contradicted`, `evidence_unresolved`, `observation_too_old`.

### Bundle states

| State | Condition |
| --- | --- |
| `intact` | Every expected path is a verified match. |
| `plausibly_intact` | Every expected path matches, some of them only by sample. |
| `damaged` | At least one expected path is changed or missing. |
| `unresolved` | Otherwise. |

DESIGN.md §12.3 writes the second "plausibly intact".

### Report outcomes

Each expected path of a [bundle check](#get-apibundle-checksscan) is one
of:

| Outcome | Meaning |
| --- | --- |
| `verified_match` | A full read recognized the expected Blob, at a confirmed location. |
| `sample_match` | A sample comparison with the expected Blob agreed, at a confirmed location. |
| `changed` | At a confirmed location, a full read recognized other content (`found`), a size or sample comparison with the expected Blob differed, earlier evidence at that same file had already ruled the expected Blob out so that the scan did not compare it again (the `reason` begins "not compared again"), or something other than a regular file is there (`kind`). |
| `missing` | A complete, stable listing confirmed at its path, of the file's directory or a directory above it, shows nothing, or no directory, where the path leads. |
| `unresolved` | Anything else: a read that failed, was unstable, or had no baseline, a location that could not be confirmed, a directory on the way that the scan did not list usably. |

## Routes

| Method and path | Purpose |
| --- | --- |
| [`GET /api/status`](#get-apistatus) | Progress, queue, catalog summary, `data_version` |
| [`GET /api/tree`](#get-apitree) | Subdirectories with counts |
| [`GET /api/dir`](#get-apidir) | A directory and its entries |
| [`GET /api/location`](#get-apilocation) | A path's occurrences and evidence |
| [`GET /api/search`](#get-apisearch) | Current paths containing a text |
| [`GET /api/blobs`](#get-apiblobs) | Blobs with their current paths |
| [`GET /api/blobs/{id}`](#get-apiblobsid) | One Blob |
| [`GET /api/blobs/{id}/artifacts/{name}`](#get-apiblobsidartifactsname) | A Blob's thumbnail |
| [`PUT /api/blobs/{id}/thumbnail-override`](#put-apiblobsidthumbnail-override) | Show another Blob's thumbnail for a Blob |
| [`DELETE /api/blobs/{id}/thumbnail-override`](#delete-apiblobsidthumbnail-override) | Show a Blob's own thumbnail again |
| [`GET /api/scans`](#get-apiscans) | Scans |
| [`POST /api/scans`](#post-apiscans) | Request a scan |
| [`GET /api/scans/{id}`](#get-apiscansid) | One scan with diagnostics |
| [`POST /api/scans/{id}/cancel`](#post-apiscansidcancel) | Cancel a scan |
| [`GET /api/suggestions`](#get-apisuggestions) | Advisors' suggestions |
| [`POST /api/suggestions/{id}/accept`](#post-apisuggestionsidaccept) | Accept a scan or link suggestion |
| [`GET /api/tags`](#get-apitags) | Hierarchies and tags |
| [`POST /api/tag-hierarchies`](#post-apitag-hierarchies) | Create a hierarchy |
| [`POST /api/tags`](#post-apitags) | Create a tag |
| [`GET /api/tags/{id}`](#get-apitagsid) | What a tag is assigned to |
| [`PATCH /api/tags/{id}`](#patch-apitagsid) | Rename a tag |
| [`POST /api/assignments`](#post-apiassignments) | Select a tag for a target |
| [`GET /api/lineages`](#get-apilineages) | Lineages |
| [`POST /api/lineages`](#post-apilineages) | Create a Lineage |
| [`GET /api/lineages/{id}`](#get-apilineagesid) | One Lineage |
| [`PATCH /api/lineages/{id}`](#patch-apilineagesid) | Rename a Lineage |
| [`DELETE /api/lineages/{id}`](#delete-apilineagesid) | Remove a Lineage |
| [`POST /api/lineages/{id}/revisions`](#post-apilineagesidrevisions) | Add a revision |
| [`PATCH /api/revisions/{id}`](#patch-apirevisionsid) | Edit a revision |
| [`DELETE /api/revisions/{id}`](#delete-apirevisionsid) | Remove a revision |
| [`GET /api/converters`](#get-apiconverters) | Registered converters |
| [`POST /api/converters`](#post-apiconverters) | Register a converter |
| [`GET /api/converters/{name}/{version}`](#get-apiconvertersnameversion) | One converter with its script |
| [`GET /api/manifests`](#get-apimanifests) | Manifests: all, of a Blob, or of the file at a path; filtered, a page at a time |
| [`GET /api/manifests/{id}`](#get-apimanifestsid) | One manifest |
| [`GET /api/manifests/{id}/records`](#get-apimanifestsidrecords) | A manifest's records, a page at a time, filtered, with their links; or one element of each |
| [`GET /api/files`](#get-apifiles) | The files below a directory, and whether each would resolve |
| [`POST /api/link-statements`](#post-apilink-statements) | Submit a link statement |
| [`GET /api/link-statements`](#get-apilink-statements) | Link statements, or those that name a manifest |
| [`GET /api/link-statements/{id}`](#get-apilink-statementsid) | One statement with its lines and checks |
| [`POST /api/link-statements/{id}/withdraw`](#post-apilink-statementsidwithdraw) | Withdraw a statement |
| [`POST /api/link-statements/{id}/dismiss`](#post-apilink-statementsiddismiss) | Dismiss a bundle's check at a base |
| [`POST /api/link-statements/{id}/undo-dismiss`](#post-apilink-statementsidundo-dismiss) | Show a dismissed base again |
| [`GET /api/bundle-checks/{scan}`](#get-apibundle-checksscan) | One bundle check with its report |
| [`GET /api/history`](#get-apihistory) | Semantic operation log |
| [`POST /api/root/adopt`](#post-apirootadopt) | Adopt a changed root identity |
| [`GET /api/settings`](#get-apisettings) | Settings |
| [`PUT /api/settings`](#put-apisettings) | Change settings |

Every `GET` route also answers `HEAD`.

### Status

#### `GET /api/status`

Never waits for the worker.

| Field | Type | |
| --- | --- | --- |
| `busy` | Progress \| null | The running scan. |
| `queued` | integer[] | IDs of scans waiting to run, in order. |
| `data_version` | integer | See [polling](#polling-and-data_version). |
| `info` | object \| null | Catalog summary, below; null only if it could not be read. |
| `last_scan` | object \| null | The last scan this server process ran: `{scan_id, outcome, publication_seq, error, summary}`, with the scan's [outcome](#scan-states-and-outcomes) and [summary](#scan-summary). |
| `recovered` | integer | Scans recorded as abandoned at this start. |

`info`:

| Field | Type | |
| --- | --- | --- |
| `catalog`, `root` | string | Absolute directories (local display form, not `pathenc`). |
| `archive_id` | string | `archive_…` |
| `epoch` | object \| null | The active identity epoch, null before the first scan: `{id, number, fs_context, root_ino, reason, created_at}`. `fs_context` describes the filesystem; `reason` is `initial` or `adopted after root identity change`. |
| `epochs` | integer | |
| `publication_seq` | integer | Last publication; 0 before the first. |
| `pending_root_change` | object \| null | Set while scans are blocked because the root's identity changed: `{reason, message, fs_context, root_ino, previous_fs_context, previous_root_ino, detected_at, scan_id}`; `reason` is `root_replaced` or `filesystem_context_changed`. |
| `verify_horizon_days` | integer | |
| `scans`, `blobs`, `semantic_ops` | integer | Totals. |

### Browsing

#### `GET /api/tree`

Query: `path` (optional, default `""`). The current subdirectories of
`path`, by name. An empty array if `path` is not a current directory.

Response: array of `{name, path, status, has_subdirs, counts, listing}`,
with `status` an [entry status](#entry-statuses), `counts` the
[Counts](#counts) of that subdirectory, and `listing` as in
[Entry](#entry).

#### `GET /api/dir`

Query: `path` (optional, default `""`), `history` (optional, `true` or
`false`, default `false`).

| Field | Type | |
| --- | --- | --- |
| `path` | string | Normalized. |
| `crumbs` | object[] | `{name, path}` from the root (`name` `""`) down to `path`. |
| `dir` | Entry \| null | The directory's current occurrence, with `subtree`. |
| `previous` | Entry \| null | When there is no current occurrence: the latest one at this path. |
| `entries` | Entry[] | Current children, by name; directories carry `subtree`. |
| `history` | Entry[] | With `history=true`: children with no current occurrence, the latest occurrence of each. Otherwise empty. |
| `truncated` | boolean | `entries` was cut at 20,000. |

A path never seen gives `dir` and `previous` null and empty lists, not
404.

#### `GET /api/location`

Query: `path` (optional, default `""`, the root). 404 if the catalog has
recorded nothing at that path.

| Field | Type | |
| --- | --- | --- |
| `path` | string | |
| `current` | Entry \| null | The present occurrence. |
| `occurrences` | Entry[] | Every occurrence at this path, all epochs, newest first. |
| `events` | object[] | Evidence about this path, newest first: `{at, order, scan, operation, published, outcome, kind, summary, ok}`. `kind` is `observation`, `listing`, or `read`; `scan` the scan ID; `order` the event order within it; `published` whether that scan was published; `outcome` its outcome (null while it runs); `summary` a sentence; `ok` whether the evidence is good (null for a comparison without a baseline). |
| `same_inode` | object[] | Other paths with the same inode and kind in the active epoch, "not proof" of identity: `{path, status, present, ended_at}`, `status` being the content state (`verified`, `plausible`, `changed`, `unidentified`) or `gone`. |
| `revisions` | RevisionRef[] | Revisions of the current Blob, when `current.status` is `verified`. |
| `manifests` | [Manifest](#manifest)[] | The manifests of `current.blob`, under the same condition as `links`, oldest first. |
| `links` | object[] | The current [links](#link) of `current.blob` when `current.status` is `verified`, `modified`, or `plausible` (like tags, they describe this file only when it is `verified`), each with three more fields: `applies`, true for a link of a bundle that occurs at this location; `bundle_base`, that bundle's base when `applies`, else null; and `check`, the bundle's latest [check](#bundle-check) at that base, or null when there is none, in particular when the link applies only because the bundle was declared there and was never checked there: no state is claimed then. A bundle occurs here when the file sits at the link's `path` under a directory where the bundle was declared (its `base`) or has been checked (DESIGN.md §12.2, "Scope"), unless its latest check there is [dismissed](#post-apilink-statementsiddismiss). |

#### `GET /api/search`

Query: `q` (required; 400 if absent). Current entries of the active epoch
whose path contains `q`, by path, the root excluded; leading and trailing
whitespace of `q` is ignored, and a blank `q` gives `[]`.

* Only ASCII letters match regardless of case: `q=pfel.t` finds
  `Äpfel.TXT`, `q=Äpfel` finds it, `q=äpfel` does not.
* `q` is compared with each path as a UI shows it, with `/` before it:
  `q=/a` finds `a.txt` and `docs/a.txt`, not `ba.txt`. A path matches
  when it contains `q` as typed, or `q` read in the [text form](#paths):
  `q=%FF` finds a name holding the byte `0xFF`, and both `q=100%25` and
  `q=100%` find `100%.txt`. `%` and `_` are no wildcards.

Response: Entry[] (without `subtree`).

### Blobs

#### `GET /api/blobs`

Query: `filter` (optional, a [blob filter](#blob-filters); others are
400), `q` (optional). With `q`, a Blob is listed when `q` is a substring
of its ID or of a current path whose content evidence is about it:
verified or plausible, but also ruled out (`changed`), so a Blob can match
through a path that its `paths` does not list. Paths match as in a
[search](#get-apisearch): only ASCII letters regardless of case, with
`/` before each path, `q` as typed or read in the text form; the ID
contains `q` as typed, `%` and `_` literal.

Response: array of

| Field | Type | |
| --- | --- | --- |
| `id` | string | `blob_…` |
| `size` | integer | |
| `created_at` | integer | When it was admitted. |
| `format` | string \| null | As in Entry. |
| `present` | integer | Number of current paths. |
| `paths` | string[] | Current paths where the Blob is verified or plausible, sorted. |
| `tags` | Assignment[] | |
| `lineages` | integer | Live Lineages with a live revision of the Blob, as in Entry. |

#### `GET /api/blobs/{id}`

404 for an unknown ID.

| Field | Type | |
| --- | --- | --- |
| `id`, `size`, `created_at` | | As in the list. |
| `admitted_scan` | integer | Scan that first recognized it. |
| `admitted_path` | string | Where. |
| `thumbnail` | [Thumbnail](#thumbnail) \| null | As in [Entry](#entry). |
| `thumbnail_override` | string \| null | The Blob whose thumbnail this Blob's override names; null without an override. It stays set while that Blob has no thumbnail, and `thumbnail` is then this Blob's own. |
| `metadata` | object[] | Extractor output: `{extractor, version, config, payload, scan, created_at}`; `config` is JSON text, `payload` an object, e.g. `{"format": "pdf", "version": "1.7"}`. A [thumbnail](#extractors) payload has `source` and, when there is an image, `artifact` (its path in the catalog directory), `media_type`, `size`, `width`, and `height`. The hash of the artifact that the catalog keeps with it is left out. |
| `baselines` | string[] | Sampling policies with a stored sample baseline; only files over 1 MiB have one. |
| `occurrences` | object[] | Every occurrence whose content evidence or last verification is this Blob, any epoch: `{path, status, present, verified_at, content_at, ended_at, end_reason}`. `status` is `formerly_verified` where the location now holds other content. |
| `recognitions` | integer | Full reads that recognized it. |
| `tags` | Assignment[] | |
| `revisions` | RevisionRef[] | |
| `links` | [Link](#link)[] | Every current link of the Blob, by statement and line. Links attach to content: they stay when no file holds it. |
| `manifests` | [Manifest](#manifest)[] | The Blob's [manifests](#manifests), oldest first. |

#### `GET /api/blobs/{id}/artifacts/{name}`

An artifact of Blob `id`, such as a thumbnail: a file in the catalog
directory, under `artifacts/<id>/`, which an extractor result of the Blob
refers to. For a thumbnail, `id` and `name` are the `blob` and `name` of
a view's [Thumbnail](#thumbnail). The lookup waits for
the worker like any route that reads the catalog; the file is read from
the catalog directory, never from the scanned tree.

Response: the file, with its media type (`image/png` for a thumbnail) as
`Content-Type`, `Cache-Control: private, max-age=31536000, immutable`, and
`X-Content-Type-Options: nosniff`. The name stands for one extractor
identity (version and settings), whose result for a Blob never changes,
so the bytes under one URL never do; a newer thumbnail has another name.
404, in the [error shape](#errors), for an unknown Blob or a name that no
result of the Blob refers to, and also when the result exists but its file
is missing from the catalog directory (deleted, or lost in a crash). Views
keep naming such an artifact; the next `verify` that names the extractor
and reads the content makes the file again, with the same bytes. Like
every `/api` route it needs the
[token](#authentication), so an `<img>` element cannot load it directly: a
browser fetches it with the header and shows the result.

#### `PUT /api/blobs/{id}/thumbnail-override`

Body: `{"blob": string}`, a Blob ID. From now on every view of Blob `id`
shows the thumbnail of `blob` (DESIGN.md §11): its own
[thumbnail](#thumbnail), not what its own override names, and `id`'s own
while `blob` has none. The override belongs to the content, so every
file that holds `id` shows it, and it outlives the files of `blob`.
Response: `{}`.

A semantic operation, `set_thumbnail_override` in the
[history](#get-apihistory), with the change
`{"entity": {"thumbnail_of": id}, "before": <Blob ID or null>, "after": blob}`.
Setting the same override again changes nothing and logs nothing;
another `blob` replaces it.

404 when either Blob is unknown; 400 when `blob` is `id`. 409 when `blob`
has no thumbnail (OPEN_QUESTIONS.md Q18): the request is refused, with a
message that says what to do:
verify a file that holds `blob` with the thumbnail extractor, or, if its
content gave no image or has a format without thumbnails, choose another
Blob.

#### `DELETE /api/blobs/{id}/thumbnail-override`

No body. Views of Blob `id` show its own thumbnail again. Response: `{}`.
A semantic operation, `clear_thumbnail_override`, with the change
`{"entity": {"thumbnail_of": id}, "before": <Blob ID>, "after": null}`;
without an override nothing changes and nothing is logged. 404 for an
unknown Blob.

### Scans

#### `GET /api/scans`

Response: [Scan](#scan)[], newest first.

#### `POST /api/scans`

Body:

| Field | Type | |
| --- | --- | --- |
| `operation` | operation | Required. |
| `targets` | Target[] | Required, at least one. |
| `extractors` | object[] | Optional, `verify` only: extractors to run besides the default ones, each `{name, config}`. `name` is a request-only [extractor](#extractors); `config` (optional) is a JSON object of its settings, absent for the defaults. |
| `bundle` | string | Optional, `check` or `verify` only: a bundle (`stmt_…`) to [check](#checking-a-bundle) at the one target. |
| `request_id` | string | Optional; see [retries](#request-ids-and-retries). |

Response: `{id, public_id}` of the queued scan. The scan runs when the
worker reaches it; follow it with `GET /api/status` or
`GET /api/scans/{id}`. While another scan runs, the request itself waits
(see [above](#requests-while-a-scan-runs)). 400 for an invalid target, and
for `extractors` that are not empty in a `check` or `inventory` request
(Check refuses extractor requests, DESIGN.md §4.2; only `sniff`, which
needs no request, runs on its full reads), that name an unknown or a
default extractor or one extractor twice, or whose settings the extractor
refuses. 400 also for a [`compare_blob`](#target) on a directory target
or in an `inventory`, or two different ones for one file; 404 for one that
names an unknown Blob. 400 for [`manifests`](#target) on a directory
target or in a `check` or `inventory`, and for a rendering that names
neither or both of `extractor` and `converter`, a built-in extractor other
than `json` and `jsonl`, a built-in with a `version` or a `config` other
than `{}`, a converter without `version`, or a `config` that is not an
object; 404 for a converter not registered under that name and version. For `bundle`: 400 in an `inventory`, without
exactly one target that is a directory of unlimited depth, or for a
statement that is not a bundle; 404 for an unknown statement; 409 for one
that is superseded or withdrawn. A target that does not exist is not an
error here: the scan reports it as a `target_unresolved` gap.

#### `GET /api/scans/{id}`

`id` is the numeric scan ID; 404 if unknown.

| Field | Type | |
| --- | --- | --- |
| `scan` | Scan | |
| `diagnostics` | object[] | `{at, severity, code, message, path}` (`path` may be null), at most 1,000. |
| `diagnostics_total` | integer | |
| `proposal` | object \| null | For a scan requested by accepting a suggestion: that [Suggestion](#suggestion) as it was accepted. |
| `bundle_check` | [Bundle check](#bundle-check) \| null | For a published scan that named a `bundle`: its check, without the report. |
| `manifests` | [Manifest](#manifest)[] | The manifests its reads made, oldest first, at most 1,000: renderings of content that had no manifest under that identity. A rendering that made none says why in a diagnostic (`<extractor>: no manifest: …`). |
| `manifests_total` | integer | All of them. |

#### `POST /api/scans/{id}/cancel`

No body. Never waits for the worker. Response `{"cancelled": "<result>"}`
with a [cancellation result](#cancellation-results); `not_found` (still
200) when the scan is neither running nor queued. A queued scan is closed
as `cancelled` when its turn comes.

`running` means that the request was recorded, not that the scan will
stop. The scanner looks for a cancellation only between steps: before
each target, each directory listing, each file of a listing, and each
read attempt; the file being read is finished first. A program that an
[extractor](#extractors) or a converter runs for that file is stopped
within about a second (`extractor_cancelled` in the
[diagnostics](#diagnostics)), and the file's content result is kept.
When it notices the cancellation, it stops, publishes what it finished
as `finished_with_gaps`, sets `summary.cancelled`, and records a
`cancelled` gap. A scan that reaches its end without passing such a
point, for example when the request arrives while it reads its last
file, finishes as if it had not been cancelled: possibly `succeeded`,
with no `cancelled` gap; but while the file being read runs extractors
or converters, a cancellation that arrives as they run, or as they
finish, ends the scan cancelled too.

### Suggestions

#### `GET /api/suggestions`

Response: [Suggestion](#suggestion)[], computed afresh from the catalog,
by priority.

#### `POST /api/suggestions/{id}/accept`

Body: optional. Without a `Content-Type`, the body is ignored; with one,
it must be JSON `{"request_id": "<id>"}` (`request_id` optional).

Accepts a suggestion whose action is `scan` or `link_statements`, and
records the suggestion as the provenance of what it does, atomically:

* `scan`: queues the scan it proposes, with its `extractors` and
  `bundle`. Response: `{id, public_id}` of the scan.
* `link_statements`: submits each statement it proposes, as
  [`POST /api/link-statements`](#post-apilink-statements) would, with
  the advisor as the submitter: `{"name": "sidecar-links", "version":
  "<advisor_version>", "configuration": "…"}`. Response:
  `{"statements": [...]}`, each as an accepted statement there. Each
  statement's `submit_link_statement` operation names the advisor in the
  [history](#get-apihistory).

409 if the suggestion is no longer offered (the catalog changed since),
and for `link_statements` if a line no longer resolves: nothing is then
recorded, and the message gives each failing statement with its
[reasons](#statement-failure-reasons). 400 for a suggestion of another
type.

### Tags

Each hierarchy is an exclusive tree: a target holds at most one tag of a
hierarchy. Names are trimmed, must not be empty, must not contain `/`, and
are unique among siblings (case-sensitive).

#### `GET /api/tags`

Response: hierarchies by name, `{id, name, tags}`; `tags` by path, each
`{id, name, parent, path, usage}` with `parent` the parent tag ID or null
and `usage` the number of targets assigned this tag itself.

#### `POST /api/tag-hierarchies`

Body: `{"name": string}`. Response: `{"id": "hier_…"}`. 409 if the name
exists.

#### `POST /api/tags`

Body: `{"hierarchy": string, "parent": string | null, "name": string}`.
`parent` (optional) is a tag of the same hierarchy (400 otherwise); null or
absent makes a top-level tag. Response: `{"id": "tag_…"}`. 404 for an
unknown hierarchy or parent, 409 for a taken name.

#### `GET /api/tags/{id}`

Everything assigned the tag or one of its descendants. 404 if unknown.

| Field | Type | |
| --- | --- | --- |
| `tag` | object | `{id, name, parent, path, usage}`; here `usage` counts the targets listed below. |
| `blobs` | object[] | `{id, size, tag_path, paths}`: the Blob, the tag it holds, and its current paths. |
| `lineages` | object[] | `{id, label, tag_path, lineage}`: `label` is the title, `lineage` null. |
| `revisions` | object[] | `{id, label, tag_path, lineage}`: `label` is the revision label or ID, `lineage` the Lineage ID. |

#### `PATCH /api/tags/{id}`

Body: `{"name": string}`. Response: `{}`. 404 for an unknown tag, 409 for
a taken name.

#### `POST /api/assignments`

Body:

| Field | Type | |
| --- | --- | --- |
| `target_kind` | `"blob"` \| `"lineage"` \| `"revision"` | Required. |
| `target` | string | Required. ID of the Blob, Lineage, or revision. |
| `hierarchy` | string | Required. |
| `tag` | string \| null | A tag of that hierarchy, replacing the target's current one; null or absent removes it. |

Response: `{}`. 400 for an unknown target kind or a tag of another
hierarchy, 404 for an unknown target, hierarchy, or tag. Tagging a Blob
tags its content wherever it is: every copy shares the tag.

### Lineages

A Lineage is a titled set of revisions; each revision is a Blob with an
optional label and parent revisions in the same Lineage (a DAG).
Lineages and revisions are removed by tombstoning; they stay readable.

#### `GET /api/lineages`

Response: the live Lineages by title (case-insensitive):
`{id, title, created_at, revisions, tags}`, `revisions` counting the live
ones.

#### `POST /api/lineages`

Body:

| Field | Type | |
| --- | --- | --- |
| `title` | string | Required, not blank. |
| `revisions` | object[] | Optional. Each `{blob, label, parents}`: `blob` required; `label` optional string or null; `parents` optional, the indexes (integers) of earlier revisions in this list. |
| `suggestion` | string | Optional: a currently offered `create_lineage` suggestion this accepts (409 if no longer offered, 400 if of another type). The Lineage is made from `title` and `revisions` as sent, which may differ from the suggestion. |
| `modifications` | any JSON | Optional, with `suggestion`: recorded with the provenance as how the user changed the proposal. |
| `request_id` | string | Optional. |

Response: `{"id": "lin_…"}`. 404 for an unknown Blob.

#### `GET /api/lineages/{id}`

Also for removed Lineages. 404 if unknown.

| Field | Type | |
| --- | --- | --- |
| `id`, `title`, `created_at` | | |
| `removed` | boolean | |
| `tags` | Assignment[] | |
| `revisions` | object[] | Parents first (ties by creation): `{id, label, blob, blob_size, format, created_at, removed, parents, tags, paths}`, `parents` revision IDs, `format` the `sniff` format name or null, `paths` the Blob's current paths. Removed revisions are included. |

#### `PATCH /api/lineages/{id}`

Body: `{"title": string}`, not blank. Response: `{}`. 404 if unknown.

#### `DELETE /api/lineages/{id}`

Removes the Lineage (again: no change). Response: `{}`.

#### `POST /api/lineages/{id}/revisions`

Body:

| Field | Type | |
| --- | --- | --- |
| `blob` | string | Required. |
| `label` | string \| null | Optional. |
| `parents` | string[] | Optional: live revisions of this Lineage. |
| `suggestion` | string | Optional: a currently offered `add_revision` suggestion this accepts, recorded as provenance (409 if no longer offered, 400 if of another type). The revision is made from the body as sent. |
| `request_id` | string | Optional. |

Response: `{"id": "rev_…"}`. 400 if the Lineage was removed or a parent is
removed or from another Lineage.

#### `PATCH /api/revisions/{id}`

Body, both optional:

* `label`: a string sets the label (trimmed); `null` or an empty string
  clears it; absent, it is unchanged. Any other type is 400.
* `parents`: string[] replaces the parents: live revisions of the same
  Lineage, not the revision itself, not one of its descendants (400).

Response: `{}`. 400 for a removed revision.

#### `DELETE /api/revisions/{id}`

Removes the revision. Response: `{}`. 404 if unknown or already removed.

### Manifests

A manifest (DESIGN.md §12.1) is a Blob whose content an extractor has
rendered as JSON records, kept in the catalog one row per record. The file
itself is plain and stays where it is: making it a manifest adds no file
to the tree and changes nothing in it. A file becomes a manifest only
because a `verify` request asks for it, in a file target's
[`manifests`](#target); that request is the record of the decision, also
when rendering fails. Two built-in extractors render files that are JSON
already:

* `json`: the file is one JSON document, one record;
* `jsonl`: JSON Lines, one record per line.

A record is any JSON value, parsed strictly (no comments, trailing commas,
`NaN`, …). JSON Lines must be UTF-8 with every line one JSON value, which
JSON whitespace may surround (a `\r` before the `\n` is allowed); only the
final line terminator is optional. A blank line, a byte-order mark,
anything after a value on its line, or bytes that are not UTF-8 fail the
whole file. An empty file is a JSON Lines manifest without records, and
not a JSON document. A file over 64 MiB is not rendered.

A file in any other format is rendered by a **converter**: a Python script
with PEP 723 inline metadata, registered under a name and version.
Filestore has `uv` prepare the script's environment (`uv sync --script`,
then `uv python find --script`) and runs the environment's interpreter on
the script itself, so that the converter is the scanner's own child and
stops with it. It receives the file open on descriptor 3 (`/dev/fd/3`),
never its path, and its configuration, the canonical JSON text of the
request's `config`, as its only argument; it prints JSON Lines, which the
rules above judge, and exits with status 0. A converter's run has 120 s,
`uv` preparing the environment and installing the script's dependencies
included; the first run of a script needs network access for that, and
later runs find its environment cached. A missing `uv`, a run past the
deadline, an exit status other than 0, more than 64 MiB of output, or
output that breaks the rules gives no manifest and a diagnostic, which
quotes the end of what it wrote to standard error. Content that already
has a converter's manifest under the same identity is not rendered by it
again. Converters have their own namespace: a converter may be called
`json`, and its manifests are not the built-in's.

Three limits of converters:

* `uv` runs without its configuration files (`uv.toml`, `pyproject.toml`,
  `.python-version`), the user's own included. The `UV_*` environment
  variables of the `filestore` process do reach it, and are the way to
  give it an index (`UV_INDEX_URL`), offline mode (`UV_OFFLINE`), or a
  proxy (`HTTPS_PROXY`). `UV_NO_CACHE` is not supported: the script's
  environment does not outlive `uv sync` then, and a converter runs only
  in its own environment, so every run fails.
* A converter's identity is its name, version, and configuration: not
  the Python version, nor the versions of its dependencies. Pin both in
  the script's metadata (`requires-python`, `dependencies`) so that it
  renders the same records on every host; otherwise a re-run elsewhere
  may conflict with the stored manifest.
* `uv` keeps one environment per converter script, that is, per catalog
  and converter version, under `$UV_CACHE_DIR/environments-v2/`
  (`~/.cache/uv/environments-v2/` by default), named after the converter.
  Filestore never removes them; removing one is safe: the next run makes
  it again, from uv's cache or the network.

The records come from the full read that recognized the file's Blob and
are stored with its content result, whether or not the file's location
could be confirmed and whether or not the scan is published. A rendering
that fails stores nothing: the file stays an ordinary Blob, and a
[diagnostic](#diagnostics) says why. There is one manifest per Blob and
identity: its `kind` (`builtin` or `converter`), and the extractor's or
converter's name, version, and configuration. Rendering the same content
again stores nothing new, and
records that differ from the stored ones are an
`extractor_output_conflict` that keeps the first. Identical bytes found
elsewhere have the same manifest. `filestore rebuild` leaves manifests
alone: they are evidence, like a Blob's metadata.

#### `GET /api/converters`

Every registered converter, by name and then version (bytewise):
`{name, version, created_at, op, bytes, manifests}`, where `op` is its
`register_converter` operation in the [history](#get-apihistory), `bytes`
the size of its script, and `manifests` the number it has rendered. The
scripts are left out.

#### `POST /api/converters`

Body: `{"name": string, "version": string, "script": string,
"request_id": string}`, `request_id` optional
([retries](#request-ids-and-retries)). Registers `script`, the text of a
Python script with PEP 723 inline metadata, as converter `name` version
`version` (DESIGN.md §12.1). Registering runs nothing: neither the
script nor `uv`. The text is stored and never changes; a changed script
is a new version. Response: `{"name", "version", "op": "op_…"}`, or
`{"op": null}` with the name and version when the converter is
registered with this text already, which changes and logs nothing. A
semantic operation, `register_converter`, with the change
`{"entity": {"converter": name, "version": version}, "before": null, "after": {"bytes": B, "lines": L}}`;
the text is in the converter, which `GET /api/converters/{name}/{version}`
shows. 400 for a name or version that is not 1 to 64 lowercase ASCII
letters, digits, `.`, `_`, and `-`, starting with a letter or digit, and
for a script that is empty or blank or larger than 1 MiB (in UTF-8), or
that has no PEP 723 `# /// script` block (none, only one of another type,
one without its closing `# ///`, or two), as PEP 723's rule finds
blocks; 409
when `name` and `version` are registered with another script.

#### `GET /api/converters/{name}/{version}`

A converter as listed, with `script`, its text. 404 if unknown.

#### `GET /api/manifests`

Query, all optional: `blob` (a Blob ID) or `path` (a [path](#paths)),
not both (400); `q`, text; `offset` (manifests to skip, default 0) and
`limit` (1 to 2,000, the default). The [manifests](#manifest) of that
Blob, or of the content of the current file at `path`, as the location
view shows it: the Blob the file is `verified`, `modified`, or
`plausible` as; none while it is unidentified or ruled out (`changed`).
Without either, every manifest. With `q`, only those with a current
path that contains it, compared as in a [search](#get-apisearch) (with
`/` before the path, and `q` as typed or read in the text form, so that
`/many/m0001.json` and `%FF` find what the list shows so), or whose
rendering's `name`, or `name` and `version` with a space between them
(`ia-files 2`), contains it; only ASCII letters match regardless of
case, and `%` and `_` are no wildcards. Newest first, a page of them:

| Field | Type | |
| --- | --- | --- |
| `manifests` | [Manifest](#manifest)[] | At most `limit`. |
| `total` | integer | Manifests that match, on this page or not. |
| `offset`, `limit` | integer | As used. |

404 for an unknown Blob or a path with no current occurrence; 400 for an
`offset` below 0 or a `limit` out of range. This is how a tool finds the
ID that a [link statement](#link-statements) names.

#### `GET /api/manifests/{id}`

A [Manifest](#manifest). 404 if unknown.

#### `GET /api/manifests/{id}/records`

Query, all optional: `offset` (records to skip, default 0), `limit`
(1 to 1,000, default 100), and filters that a record must pass:

* `path`: a SQLite JSON path (`$.files[0].name`, `$."a key"`,
  `$.list[#-1]`) that must name an element of the record, a JSON `null`
  included;
* `equals` (only with `path`): a JSON value that the element must equal:
  of the same JSON type, integers and reals counting as different, as do
  `true` and `1`, and with the same value: integers exactly, however
  large (`-0` only equals `-0`), reals as 64-bit floating point (`1.5`
  equals `1.50`), strings after unescaping, arrays and objects as their
  minified text. A string needs its quotes: `equals="crab.mp4"`,
  URL-encoded;
* `contains`: text that the record's minified JSON must contain, case
  and all.

And `select` (optional): a JSON path, as for `path`. The page then gives,
instead of each record, the element at that path, in `values`: what a
tool needs of every record, such as the file name each one gives, without
the records themselves. And `data` (optional, `true` or `false`, default
`true`): with `false`, each record of `records` leaves `data` out and
gives its `ordinal`, `links`, and `links_total` only: records never
change, and their links do, so a view that holds a page can refresh its
links alone.

| Field | Type | |
| --- | --- | --- |
| `manifest` | string | `manifest_…` |
| `total` | integer | Records that pass the filters. |
| `offset`, `limit` | integer | As used. |
| `records` | object[] | Without `select` (`[]` with it), by ordinal: `{ordinal, data, links, links_total}`, `data` the record's JSON as stored, its numbers and key order included (omitted with `data=false`); `links` the first 100 current links that name the record, by statement and line, as [record links](#record-links), and `links_total` all of them. A link names a record when its line gives that `record`, or, in a manifest of one record, gives `entry` alone. |
| `values` | object[] | With `select` (`[]` without it), by ordinal: `{ordinal, found, value}`, `found` whether the path names an element of the record, a JSON `null` included, and `value` that element's JSON as stored, null when not found. |
| `links_to_manifest` | object[] | The first 100 current links to the manifest as a whole (lines with neither `record` nor `entry`), by statement and line, as [record links](#record-links); the same on every page. |
| `links_to_manifest_total` | integer | All of them. |

So one request gives a page of records with the files linked to each,
as a manifest's view shows them.

##### Record links

| Field | Type | |
| --- | --- | --- |
| `statement` | string | Its statement, `stmt_…` |
| `bundle` | boolean | The statement declares a bundle. |
| `ordinal` | integer | Its line among the statement's links, from 0. |
| `blob` | string | The linked Blob. |
| `path` | string \| null | In a bundle, the file's path in the bundle; null otherwise. |
| `entry`, `role` | string \| null | The line's `entry` and `role`. |
| `paths` | string[] | Current paths where the Blob is verified or plausible, sorted. |

400 for a `path` or `select` that is not a JSON path (checked as SQLite
reads one, also beyond a step that finds nothing), an `equals` that is not JSON or
comes without `path`, an `offset` below 0, or a `limit` out of range; 404
for an unknown manifest.

### Link statements

A link statement (DESIGN.md §12.2) asserts that a manifest describes
certain Blobs, that the Blobs form a bundle, or both. A **bundle**
(§12.3) is a fixed mapping from relative path to Blob: the layout of a
group of files that must not change, such as a mirrored item or a
directory to keep frozen. It has no location of its own; it can be
[checked](#checking-a-bundle) at any directory. A statement is a catalog
record: it never adds a file to the tree. A statement that names a
[manifest](#manifests) says that it describes the linked Blobs; its lines
may point at a record of it and an entry inside the record. A statement
that is not a bundle must name one: a sidecar, for example, one manifest
and one or a few Blobs, with no layout.

**Format.** JSON Lines: one JSON object per line, lines separated by
`\n` (a `\r` before it is ignored, and so is one final `\n`). The first
line is the header:

| Member | Required | |
| --- | --- | --- |
| `filestore_links` | yes | The format version, `1`. |
| `manifest` | unless `bundle` | A [manifest](#manifests) ID, `manifest_…`. [`GET /api/manifests`](#get-apimanifests) finds the manifests of a path or a Blob. |
| `submitter` | yes | `{"name", "version", "configuration"}`, non-empty strings: the program that produced the statement, or the frontend that submits it for a user. |
| `base` | no | A root-relative directory, in the [text form](#paths). Line paths are relative to it; without it they are root-relative. `""` is the root. |
| `bundle` | no | `true` declares a bundle; `false` is the same as absent. |
| `observed_since` | no | A publication sequence, an integer from 1: paths resolve only from observations published at or after it. |
| `replaces` | no | The ID of a current statement that this one supersedes. |

Every later line links one Blob:

| Member | |
| --- | --- |
| `blob` | A Blob ID. Taken as stated, without consulting any evidence: the submitter is responsible for it. |
| `path` | A relative path in the text form, at `base`. Without `blob` it is [resolved](#naming-a-file-by-path) to the Blob verified there. |
| `record` | The ordinal of a record of the manifest, an integer from 0; only when the statement names a manifest. |
| `entry` | A SQLite JSON path inside that record, such as `$.files[0]` or `$.formats[#-1].id`; only when the statement names a manifest. |
| `role` | A non-empty string, stored and shown, never interpreted. |

The rules: unknown members and duplicate lines (equal objects) are
rejected; a line gives `blob`, `path`, or, only in a bundle, both. In a
bundle every line gives `path`, the file's path in the bundle, which is
not empty, has no `.`, `..`, or empty components, is unique in the
statement, and does not lie below another line's path (a file of the
bundle cannot hold another; the later of the two lines fails, naming
both); a line that also gives `blob` records the path as layout
without resolving it, and `base` is required whenever a line gives no
`blob`. A statement has at least one line after the header.

With a manifest (DESIGN.md §12.2): a named `record` must exist (else
`unknown_record`); `entry` without `record` is allowed only when the
manifest has exactly one record, and refers to it (else `invalid`, or
`unknown_record` for a manifest without records); a named `entry` must be
a JSON path, checked as SQLite reads one (`$`, then steps `.key`,
`."quoted key"`, `[N]`, `[#-N]`; else `invalid`), and must resolve in the
actual record: name an element of it, a JSON `null` included (else
`entry_unresolved`). A line without either links to the manifest as a
whole. The manifest's own Blob is not linked to anything by naming it:
only lines link, and a line may name the manifest's file like any other
file. `replaces` may name a statement of another kind, such as a bundle
without a manifest superseded by one that names its file list.

#### Naming a file by path

A `path` line is resolved from the catalog alone; a statement never reads
the filesystem and never starts a scan. The path, joined to `base`,
resolves to Blob B when, in the active epoch's current view:

1. a current occurrence is there and is a regular file (else
   `location_unknown`);
2. it was verified as B, by a full read at a confirmed location (else
   `occurrence_unidentified`, also for a file that replaced the verified
   one);
3. no later size or sample comparison ruled B out (else
   `content_contradicted`);
4. its latest observation agrees with the verifying read in inode, size,
   modification time, and change time, and later content evidence is not
   about other content (else `modified_since_verification`);
5. no later read or observation of it failed or remains unresolved (else
   `evidence_unresolved`);
6. with `observed_since`, its latest observation was published at or
   after it (else `observation_too_old`).

The first rule that fails gives the reason. The remedy is the same for
each: Verify the path, then submit again. To demand fresh evidence, scan
first (an Inventory notices a file that may have changed; a Verify also
says what it holds) and pass that scan's `publication_seq` as
`observed_since`.

**Acceptance.** A statement is accepted or rejected whole. Any failing
line rejects it, nothing is recorded, and the error lists every failing
line. An accepted statement, its links, and its `submit_link_statement`
operation in the [history](#get-apihistory) are recorded together, with
the publication its paths were resolved against; a resolved line keeps
the read that verified its Blob and the observation that showed the file
unchanged (`verified_in_scan`, `observed_in_scan`). Statements are
immutable. `replaces` supersedes the named statement in the same step
(each statement at most once), and the operation logs that change too;
[withdrawal](#post-apilink-statementsidwithdraw) ends a statement without
a replacement. Both statements stay stored, and only current ones count:
a [Blob's links](#get-apiblobsid) are those of current statements. Links
of unrelated statements on one Blob coexist.

#### `GET /api/files`

Query: `path` (optional, default `""`, the root), a directory; `limit`
(optional, from 1 to 100,000, the default). Every current file below
the directory, at any depth, with whether a `path` line naming it in a
statement whose `base` is that directory would [resolve](#naming-a-file-by-path)
now: what declaring the directory a bundle would submit. Like a
statement, it reads the catalog only. 404 when no current directory is at
`path`, 400 when what is there is not a directory, and for a `limit`
out of range.

| Field | Type | |
| --- | --- | --- |
| `path` | string | The directory, normalized. |
| `files` | object[] | By path, at most `limit`: `{path, reason, message}`. `path` is relative to the directory (the line's `path`); `reason` is null when the path resolves, else the [failure reason](#statement-failure-reasons) a statement would get for it, without `observed_since`, and `message` the same explanation; both null together. |
| `total` | integer | Every current file below, listed or not. |
| `unresolved` | integer | Of them, those that would not resolve. |
| `truncated` | boolean | `files` holds fewer than `total`. |
| `others` | integer | Current entries below that are neither regular files nor directories, or whose type is unknown (symlinks, special files, entries whose metadata could not be read). A statement of the files would not name them. |
| `incomplete` | object[] | The directory itself (`path` `""`) and the directories below it whose contents the catalog has not established, by path, at most 1,000: `{path, status, issue}`, `status` the [entry status](#entry-statuses) `unlisted`, `stale` (also after a listing that failed), or `boundary`, and `issue` why its last listing attempt failed, or null. Files there may be missing from `files`; a `verify` of the directory, of unlimited depth, lists them, unless what made a listing fail (`open failed: EACCES`, …) persists. |
| `incomplete_total` | integer | All such directories. |

The answer is as of the latest publication; a statement submitted later
is resolved anew, and the statement's answer is the one that counts.

#### `POST /api/link-statements`

Body: a statement, with `Content-Type: application/jsonl` (or
`application/x-ndjson`), at most 64 MiB (a line per file: hundreds of
thousands of lines), UTF-8. Query: `request_id`
(optional; see [retries](#request-ids-and-retries)).

Response for an accepted statement:

| Field | Type | |
| --- | --- | --- |
| `id` | string | `stmt_…` |
| `op` | string | Its semantic operation, `op_…` |
| `bundle` | boolean | |
| `links` | integer | |
| `evaluated_seq` | integer \| null | The publication its paths were resolved against; null when no line was resolved. |
| `replaces` | string \| null | |

A rejected statement is 400, and its body extends the
[error shape](#errors) with `failures` and `failures_total`:

```json
{"error": "the statement was rejected and nothing was recorded; N line(s) failed: line L: <reason>: <explanation>; …",
 "failures": [{"line": L, "reason": "<reason>", "path": "<path>" | null, "message": "<explanation>"}, …],
 "failures_total": T}
```

A failure is one reason why one line fails; a line can fail for more
than one. `failures` lists them for programs, in line order: `line`
counts from 1, the header; `reason` is a
[failure reason](#statement-failure-reasons); `path` is the line's `path`
as it was given, or null when the line gives none as a string (the
header never does); `message` explains it. `failures_total` counts them
all. A statement can have hundreds of thousands of failing lines, so the
lists are cut, where §12.2 lists every failing line: `failures` holds the
first 1,000 by line, and `error`, for people, says how many lines failed
and names the first 20 failures, ending with "; and K more failures"
when there are more. Use `failures`, not `error`: a path can hold `; `
or `: `. 415 for another content type, 413 for a larger body.

#### `GET /api/link-statements`

Query: `history` (optional, `true` or `false`, default `false`) and
`manifest` (optional, a [manifest](#manifests) ID). Response: the
current [statements](#statement), or with `history=true` every
statement, newest first; with `manifest`, only those that name it. 404
for an unknown manifest.

#### `GET /api/link-statements/{id}`

A [Statement](#statement) of any status, with one more field. 404 if
unknown.

| Field | Type | |
| --- | --- | --- |
| `lines` | object[] | Its links in line order: `{ordinal, blob, path, role, record, entry, value, value_omitted, verified_in_scan, observed_in_scan, files}`. `path` is a bundle's path of the file (null outside a bundle); `record`, `entry`, `value`, and `value_omitted` are as in [Link](#link); for a line resolved from a path, `verified_in_scan` is the scan whose read verified its Blob and `observed_in_scan` the scan whose observation showed the file unchanged, both null for a line that named its Blob. `files` are the current files that hold the line's Blob where the bundle occurs: at the line's `path` under the statement's `base` and under every base of `checks`, but for a base whose latest check is `dismissed`, those whose content evidence is that Blob, verified or plausible (`modified` included, as in [Blobs](#get-apiblobs)); root-relative, by base. |

#### `POST /api/link-statements/{id}/withdraw`

No body. Withdraws a current statement: its links stop counting, and it
stays stored. A `withdraw_link_statement` operation, with the change
`{"entity": id, "before": {"status": "current"}, "after": {"status": "withdrawn"}}`.
Withdrawing it again changes nothing and logs nothing. Response: `{}`.
404 if unknown; 409 for a superseded statement (withdraw the one that
replaced it).

#### `POST /api/link-statements/{id}/dismiss`

Body: `{"base": string, "scan": integer, "request_id": string}`, with
`request_id` optional ([retries](#request-ids-and-retries)). Dismisses
the bundle's check at `base` by scan `scan`, which must be its latest
check there and be `damaged` or `unresolved`: say that the bundle is not
to be shown at that base, for a
check made at the wrong directory, or at a directory the bundle left. In
views only, while that check is the latest at `base`:

* the check's `dismissed` is true, in the statement's `checks`, in
  [`GET /api/scans/{id}`](#get-apiscansid), and in
  [`GET /api/bundle-checks/{scan}`](#get-apibundle-checksscan);
* the [location view](#get-apilocation) does not mark the bundle's links
  as applying at files under `base`, and a statement line's `files` leave
  that base out;
* the `bundle-checks` [advisor](#advisors) proposes nothing at `base`;
* the web UI does not show the bundle at `base` unless asked, nor count
  it as damaged there.

The check and its report are untouched; `filestore rebuild` recomputes
them as before. A later check at `base` is not covered: checking the
bundle there again shows it there again. Response: `{"op": "op_…"}`, or
`{"op": null}` when that check was dismissed already, which changes and
logs nothing. A semantic operation, `dismiss_bundle_check` in the
[history](#get-apihistory), with the change
`{"entity": {"bundle": id, "base": base}, "before": null | {"scan": N}, "after": {"scan": scan}}`,
`before` naming an earlier check that was dismissed at that base. 404 for
an unknown statement or a base without a check of the bundle; 400 for a
statement that is not a bundle or a `base` that is not a
[path](#paths); 409 for a bundle that is not current, when the latest
check at `base` is another scan than `scan` (review it first), or when it
is `intact` or `plausibly_intact`: dismissing a healthy check would hide
later damage there. A dismissal made earlier is unaffected.

#### `POST /api/link-statements/{id}/undo-dismiss`

Body: `{"base": string, "request_id": string}`, `request_id` optional.
Undoes the dismissal at `base`: views show the bundle there again.
Response: `{"op": "op_…"}`, or `{"op": null}` when there was no
dismissal at `base`, which changes and logs nothing. A semantic
operation, `undo_bundle_check_dismissal`, with the change
`{"entity": {"bundle": id, "base": base}, "before": {"scan": N}, "after": null}`.
404 for an unknown statement; 400 for a statement that is not a bundle or
an invalid `base`.

### Checking a bundle

A `check` or `verify` request ([`POST /api/scans`](#post-apiscans)) with
`bundle` and one target, the base directory to check, with unlimited
depth, checks the bundle there (DESIGN.md §12.3). The scan compares the
file at each of the bundle's paths under the base with the bundle's Blob
for that path, as if each file target named it in
[`compare_blob`](#target): a `verify` reads every file in full, and a
`check` reads files up to 1 MiB in full and samples larger ones against
the Blob's baseline, except where that Blob is already ruled out at the
file (see [Target](#target)): a larger file is then not sampled, only its
size compared, and the path counts as `changed`. Nothing else changes about the scan, and the bundle
may be checked at any directory: where it was declared, where it was
moved, anywhere else.

When the scan is published, every expected path is classified exactly
once, by an [outcome](#report-outcomes), from that scan's evidence alone,
and the bundle gets a [state](#bundle-states) at the base. Files under
the base that the bundle does not list are added, reported beside the
state, which they do not change. The check reads no manifest records.
The result is part of the projection: `filestore rebuild` recomputes it,
the same, from the scan's evidence and the statement. A scan that is not
published (failed, cancelled before it started) has no check.

`GET /api/scans/{id}` gives a scan's `bundle_check`; the latest check of
a bundle at each base is in [its statement](#get-apilink-statementsid).
A scan that does not name the bundle never changes a stored check, even
when it finds one of its files changed; a check's `newer_evidence` says
that a later scan changed what the catalog holds about the bundle's
files since.

#### `GET /api/bundle-checks/{scan}`

`scan` is the numeric scan ID. A [Bundle check](#bundle-check) with two
more fields; 404 for a scan without one.

| Field | Type | |
| --- | --- | --- |
| `statement` | string | The bundle. |
| `report` | object | `{counts, paths, added, structure, unlisted}`, below. |

* `counts` as in the bundle check.
* `paths`: one object per expected path, by path:
  `{path, expected, outcome, found, kind, reason}`. `path` is the bundle's
  path, relative to the base; `expected` the Blob; `outcome` a
  [report outcome](#report-outcomes); for `changed`, `found` is the Blob a
  full read recognized instead, or `kind` what is there instead of a
  regular file (`dir`, `symlink`, `other`), else both null; `reason` says
  why in words, null for a match.
* `added`: regular files under the base that the bundle does not list,
  relative to the base, sorted.
* `structure`: other entries the bundle does not account for, sorted by
  path: `{path, kind, expected}`, with `kind` what the listing shows
  (`file`, `dir`, `symlink`, `other`, or null when its metadata could not
  be read) and `expected` `"dir"` where the bundle has a directory, so
  that something else there is a difference, or null for an entry it
  does not expect, such as an empty directory.
* `unlisted`: directories under the base (`""` for the base itself) whose
  contents the scan did not establish: not listed, listed but not
  completely, stably, and at a confirmed location, or on another
  filesystem. An expected path below them that the scan did not read is
  `unresolved`, not `missing`. Files below them may be missing from
  `added`, which holds the files seen by every listing confirmed at its
  path, complete or not.

### History

#### `GET /api/history`

The semantic operation log, newest first:
`{id, kind, actor, summary, changes, created_at, advisor}`. `kind` is a
[semantic operation kind](#semantic-operation-kinds); `actor` is always
`local-user`; `summary` a sentence; `changes` an array of
`{entity, before, after}` (the values depend on `kind`); `advisor` the
advisor whose suggestion the operation accepted, or null.

### Root adoption

#### `POST /api/root/adopt`

No body. When the root directory was replaced or moved to another
filesystem (`info.pending_root_change`), scans fail until the new identity
is adopted: this starts a new identity epoch, after which earlier
occurrences are history (IMPLEMENTATION.md 1.3). Response:
`{"epoch": "epoch_…"}`. 409 when there is nothing to adopt: no scan has
recorded the root's identity yet, or it matches the active epoch, as when
the original root was put back. A pending change is then stale, and the
409 also clears `info.pending_root_change`. 500 if the root cannot be
opened.

### Settings

#### `GET /api/settings`

Response: `{"verify_horizon_days": integer}`: verifications older than this
make a file `overdue`.

#### `PUT /api/settings`

Body: `{"verify_horizon_days": integer}`, from 1 to 36,500. Response: the
same object.

## Worked examples

Run against a server for a small tree with `docs/report.txt`,
`docs/notes.md`, and two files in `photos/`. Commands are for `bash` with
`curl` and `jq`; the outputs are pasted from that run, except that the
token is replaced by `<token>`. IDs and times differ on every run.

```sh
CATALOG=~/filestore-catalog
BASE=http://127.0.0.1:7878
TOKEN=$(cat "$CATALOG/token")
H="Authorization: Bearer $TOKEN"
```

### Authenticate

Without the token:

```
$ curl -s -i "$BASE/api/status"
HTTP/1.1 401 Unauthorized
content-type: application/json
www-authenticate: Bearer
content-length: 165
date: Sat, 05 Dec 2026 20:50:42 GMT

{"error":"missing or invalid access token: open the URL that `filestore serve` printed, or send `Authorization: Bearer <token>` with the token from <catalog>/token"}
```

With it:

```
$ curl -s -H "$H" "$BASE/api/status" | jq "{data_version, busy, queued, last_scan}"
{
  "data_version": 1,
  "busy": null,
  "queued": [],
  "last_scan": null
}
```

A browser opens the URL that `serve` printed,
`http://127.0.0.1:7878/#token=<token>`; of that, the server sees only a
request for `/`, and the UI sends the token from then on.

### Inventory, then verify a directory

Inventory the whole root, and wait until scan 1 has closed:

```
$ curl -s -H "$H" -H "content-type: application/json" -d '{"operation": "inventory", "targets": [{"path": "", "kind": "dir"}]}' "$BASE/api/scans"
{"id":1,"public_id":"scan_vwgzbfzma5sqt6qyhuizdgkcnm"}
$ until [ "$(curl -s -H "$H" "$BASE/api/scans/1" | jq -r .scan.state)" = closed ]; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/scans/1" | jq ".scan | {state, outcome, publication_seq, gaps: .summary.gaps, entries: .summary.counts.entries}"
{
  "state": "closed",
  "outcome": "succeeded",
  "publication_seq": 1,
  "gaps": 0,
  "entries": 6
}
```

Verify `docs`, and this time wait until the server is idle:

```
$ curl -s -H "$H" -H "content-type: application/json" -d '{"operation": "verify", "targets": [{"path": "docs", "kind": "dir"}]}' "$BASE/api/scans"
{"id":2,"public_id":"scan_b2sns3b5tzbkydjpliiklykhsi"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/status" | jq "{data_version, busy, queued, last_scan}"
{
  "data_version": 5,
  "busy": null,
  "queued": [],
  "last_scan": {
    "error": null,
    "outcome": "succeeded",
    "publication_seq": 2,
    "scan_id": 2,
    "summary": {
      "cancelled": false,
      "counts": {
        "blobs_new": 2,
        "blobs_recognized": 0,
        "boundaries": 0,
        "bytes_read": 25,
        "dirs_listed": 1,
        "entries": 2,
        "files_verified": 2,
        "integrity_errors": 0,
        "listing_failures": 0,
        "listing_retries": 0,
        "location_unconfirmed": 0,
        "no_baseline": 0,
        "not_regular": 0,
        "other_types": 0,
        "read_retries": 0,
        "sample_match": 0,
        "sample_mismatch": 0,
        "size_mismatch": 0,
        "symlinks": 0,
        "unreadable": 0,
        "unstable": 0
      },
      "gaps": 0,
      "gaps_by_code": {},
      "targets": [
        {
          "kind": "dir",
          "path": "docs",
          "status": "done"
        }
      ]
    }
  }
}
$ curl -s -G -H "$H" --data-urlencode "path=docs" "$BASE/api/dir" | jq -c ".entries[] | {name, status, blob, format}"
{"name":"notes.md","status":"verified","blob":"blob_k7gpu7fpvlineji26yl4qtivw4","format":"text"}
{"name":"report.txt","status":"verified","blob":"blob_tkakpvlpkw7uqxlwrasnqfgzgu","format":"text"}
```

### Resolve a path to its Blob ID

```
$ curl -s -G -H "$H" --data-urlencode "path=docs/report.txt" "$BASE/api/location" | jq ".current | {path, status, blob, size, verified_at}"
{
  "path": "docs/report.txt",
  "status": "verified",
  "blob": "blob_tkakpvlpkw7uqxlwrasnqfgzgu",
  "size": 17,
  "verified_at": 1796503842408
}
```

Only `status` `verified` makes `blob` the file's content. For `modified`,
`plausible`, or `changed`, `blob` is the content the evidence is about,
not proof of what the file holds now.

### Resolve a Blob ID to its current paths

```
$ BLOB=blob_tkakpvlpkw7uqxlwrasnqfgzgu
$ curl -s -G -H "$H" --data-urlencode "q=$BLOB" "$BASE/api/blobs" | jq ".[] | {id, size, present, paths}"
{
  "id": "blob_tkakpvlpkw7uqxlwrasnqfgzgu",
  "size": 17,
  "present": 1,
  "paths": [
    "docs/report.txt"
  ]
}
$ curl -s -H "$H" "$BASE/api/blobs/$BLOB" | jq -c ".occurrences[] | {path, status, present}"
{"path":"docs/report.txt","status":"verified","present":true}
```

`photos/report-copy.txt` holds the same bytes, but it has only been
inventoried, so nothing yet says that it holds this Blob.

### Create a hierarchy and a tag, and assign it

```
$ curl -s -H "$H" -H "content-type: application/json" -d '{"name": "topic"}' "$BASE/api/tag-hierarchies"
{"id":"hier_xlzpi345wqhkfkywk3t2bjhzkq"}
$ HIER=hier_xlzpi345wqhkfkywk3t2bjhzkq
$ curl -s -H "$H" -H "content-type: application/json" -d "{\"hierarchy\": \"$HIER\", \"parent\": null, \"name\": \"finance\"}" "$BASE/api/tags"
{"id":"tag_47fhs6gkvl6f5z6bevswr5bojm"}
$ TAG=tag_47fhs6gkvl6f5z6bevswr5bojm
$ curl -s -H "$H" -H "content-type: application/json" -d "{\"target_kind\": \"blob\", \"target\": \"$BLOB\", \"hierarchy\": \"$HIER\", \"tag\": \"$TAG\"}" "$BASE/api/assignments"
{}
$ curl -s -H "$H" "$BASE/api/tags/$TAG" | jq .
{
  "blobs": [
    {
      "id": "blob_tkakpvlpkw7uqxlwrasnqfgzgu",
      "paths": [
        "docs/report.txt"
      ],
      "size": 17,
      "tag_path": "finance"
    }
  ],
  "lineages": [],
  "revisions": [],
  "tag": {
    "id": "tag_47fhs6gkvl6f5z6bevswr5bojm",
    "name": "finance",
    "parent": null,
    "path": "finance",
    "usage": 1
  }
}
```

### Retry a command with `request_id`

The second request is a retry: it returns the first one's result, and no
second scan is queued. Reusing the ID for another payload is refused:

```
$ curl -s -H "$H" -H "content-type: application/json" -d '{"operation": "check", "targets": [{"path": "docs", "kind": "dir"}], "request_id": "2f1c7a52-9d1e-4c55-8b0e-6d3f4f0c1a77"}' "$BASE/api/scans"
{"id":3,"public_id":"scan_7iqaz3trk4pba5jsfnrm33mtdu"}
$ curl -s -H "$H" -H "content-type: application/json" -d '{"operation": "check", "targets": [{"path": "docs", "kind": "dir"}], "request_id": "2f1c7a52-9d1e-4c55-8b0e-6d3f4f0c1a77"}' "$BASE/api/scans"
{"id":3,"public_id":"scan_7iqaz3trk4pba5jsfnrm33mtdu"}
$ curl -s -i -H "$H" -H "content-type: application/json" -d '{"operation": "verify", "targets": [{"path": "docs", "kind": "dir"}], "request_id": "2f1c7a52-9d1e-4c55-8b0e-6d3f4f0c1a77"}' "$BASE/api/scans"
HTTP/1.1 409 Conflict
content-type: application/json
content-length: 68
date: Sat, 05 Dec 2026 20:50:42 GMT

{"error":"this request ID was already used for a different request"}
```

### An error

A target without its `kind`:

```
$ curl -s -i -H "$H" -H "content-type: application/json" -d '{"operation": "verify", "targets": [{"path": "docs"}]}' "$BASE/api/scans"
HTTP/1.1 400 Bad Request
content-type: application/json
content-length: 122
date: Sat, 05 Dec 2026 20:50:42 GMT

{"error":"Failed to deserialize the JSON body into the target type: targets[0]: missing field `kind` at line 1 column 52"}
```

### Thumbnails

Run against a server for another tree: `media/` holds a JPEG photo
(1200×800), a PNG drawing (300×600), an MP3 with an embedded cover
(500×500), one without, and a short MP4 (640×360); `docs/` a one-page PDF
(US Letter) and a text file. ImageMagick, `pdftoppm`, and `ffmpeg` are
installed. The outputs are pasted from that run.

A Verify that names the `thumbnail` extractor, with its default settings:

```
$ curl -s -H "$H" -H "content-type: application/json" -d '{"operation": "verify", "targets": [{"path": "", "kind": "dir"}], "extractors": [{"name": "thumbnail"}]}' "$BASE/api/scans"
{"id":1,"public_id":"scan_tfxvv5nmi3zjhzubu4ob2xs3ea"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/scans/1" | jq "{outcome: .scan.outcome, extractors: .scan.extractors, ran: .scan.policy.extractors, counts: (.scan.summary.counts | {files_verified, extractor_runs, extractor_failures}), diagnostics}"
{
  "outcome": "succeeded",
  "extractors": [
    {
      "config": "{\"size\":256}",
      "name": "thumbnail"
    }
  ],
  "ran": [
    {
      "config": "{}",
      "name": "sniff",
      "version": "2"
    },
    {
      "config": "{\"size\":256}",
      "name": "thumbnail",
      "version": "1;magick=7.1.1-43 Q16 x86_64 22550;pdftoppm=25.03.0;ffmpeg=7.1.6-0+deb13u1;ffprobe=7.1.6-0+deb13u1"
    }
  ],
  "counts": {
    "files_verified": 7,
    "extractor_runs": 6,
    "extractor_failures": 0
  },
  "diagnostics": []
}
```

Six runs: the text file has a format the extractor does not handle. The
MP3 without a cover was examined, but has no image to show, so its
`thumbnail` is null. Every other `thumbnail` names the Blob whose
artifact it is, here the file's own:

```
$ curl -s -G -H "$H" --data-urlencode "path=media" "$BASE/api/dir" | jq -c ".entries[] | {name, format, blob, thumbnail}"
{"name":"clip.mp4","format":"mp4","blob":"blob_4jtoi6f3scnfkqwihhoscspwne","thumbnail":{"blob":"blob_4jtoi6f3scnfkqwihhoscspwne","name":"thumbnail-40896631abb6e18c.png","override":false}}
{"name":"drawing.png","format":"png 300×600","blob":"blob_flhs7g2fvj2q253ikeexez4p3u","thumbnail":{"blob":"blob_flhs7g2fvj2q253ikeexez4p3u","name":"thumbnail-40896631abb6e18c.png","override":false}}
{"name":"photo.jpg","format":"jpeg","blob":"blob_nmnmpkh6okxtsx3uniyfpvpnb4","thumbnail":{"blob":"blob_nmnmpkh6okxtsx3uniyfpvpnb4","name":"thumbnail-40896631abb6e18c.png","override":false}}
{"name":"song-with-cover.mp3","format":"mp3","blob":"blob_wyqiqa2updy77uxbjhrw4p26hy","thumbnail":{"blob":"blob_wyqiqa2updy77uxbjhrw4p26hy","name":"thumbnail-40896631abb6e18c.png","override":false}}
{"name":"song.mp3","format":"mp3","blob":"blob_nretzmmpbhuyyolwaph6tzkrdq","thumbnail":null}
$ curl -s -G -H "$H" --data-urlencode "path=docs" "$BASE/api/dir" | jq -c ".entries[] | {name, format, blob, thumbnail}"
{"name":"letter.pdf","format":"pdf 1.4","blob":"blob_cxssq5k5lcwwr4lu6rxl4h7z7q","thumbnail":{"blob":"blob_cxssq5k5lcwwr4lu6rxl4h7z7q","name":"thumbnail-40896631abb6e18c.png","override":false}}
{"name":"notes.txt","format":"text","blob":"blob_agnu4rw4vtvmiwvbjbvnswcc7e","thumbnail":null}
```

Every thumbnail of one extractor identity has the same name; the Blob ID
tells them apart. The photo's result, and the thumbnail itself:

```
$ BLOB=blob_nmnmpkh6okxtsx3uniyfpvpnb4
$ curl -s -H "$H" "$BASE/api/blobs/$BLOB" | jq "{thumbnail, thumbnail_override, metadata: [.metadata[] | select(.extractor == \"thumbnail\") | {version, config, payload}]}"
{
  "thumbnail": {
    "blob": "blob_nmnmpkh6okxtsx3uniyfpvpnb4",
    "name": "thumbnail-40896631abb6e18c.png",
    "override": false
  },
  "thumbnail_override": null,
  "metadata": [
    {
      "version": "1;magick=7.1.1-43 Q16 x86_64 22550;pdftoppm=25.03.0;ffmpeg=7.1.6-0+deb13u1;ffprobe=7.1.6-0+deb13u1",
      "config": "{\"size\":256}",
      "payload": {
        "artifact": "artifacts/blob_nmnmpkh6okxtsx3uniyfpvpnb4/thumbnail-40896631abb6e18c.png",
        "height": 171,
        "media_type": "image/png",
        "size": 5836,
        "source": "image",
        "width": 256
      }
    }
  ]
}
$ curl -s -D - -o photo.png -H "$H" "$BASE/api/blobs/$BLOB/artifacts/thumbnail-40896631abb6e18c.png"
HTTP/1.1 200 OK
content-type: image/png
cache-control: private, max-age=31536000, immutable
x-content-type-options: nosniff
content-length: 5836
date: Sun, 06 Dec 2026 10:04:27 GMT

$ file photo.png
photo.png: PNG image data, 256 x 171, 8-bit/color RGB, non-interlaced
```

The others came out at 256×144 (the MP4's frame), 128×256 (the drawing),
256×256 (the cover), and 198×256 (the PDF's page). A second Verify that
names the extractor finds every thumbnail in place and runs no tool:

```
$ curl -s -H "$H" -H "content-type: application/json" -d '{"operation": "verify", "targets": [{"path": "", "kind": "dir"}], "extractors": [{"name": "thumbnail"}]}' "$BASE/api/scans"
{"id":2,"public_id":"scan_p6bfyh2ot2nu46faaqcyr3hcbm"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/scans/2" | jq "{outcome: .scan.outcome, counts: (.scan.summary.counts | {files_verified, blobs_new, extractor_runs, extractor_failures}), diagnostics}"
{
  "outcome": "succeeded",
  "counts": {
    "files_verified": 7,
    "blobs_new": 0,
    "extractor_runs": 0,
    "extractor_failures": 0
  },
  "diagnostics": []
}
```

Check refuses an extractor request:

```
$ curl -s -i -H "$H" -H "content-type: application/json" -d '{"operation": "check", "targets": [{"path": "", "kind": "dir"}], "extractors": [{"name": "thumbnail"}]}' "$BASE/api/scans"
HTTP/1.1 400 Bad Request
content-type: application/json
content-length: 87
date: Sun, 06 Dec 2026 10:04:28 GMT

{"error":"a check request cannot name extractors; only a verify request may name them"}
```

### Make missing thumbnails

`media/sunset.png`, an 800×600 PNG, was added to the tree after that, and
`media` verified without asking for thumbnails. Thumbnails are in use in
this catalog, so the `thumbnail-backfill` advisor proposes a Verify of
the new file that names the extractor:

```
$ curl -s -H "$H" -H "content-type: application/json" -d '{"operation": "verify", "targets": [{"path": "media", "kind": "dir"}]}' "$BASE/api/scans"
{"id":3,"public_id":"scan_uhuadgeiajubcd3sxt4f6xf2mu"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/suggestions" | jq '.[] | select(.advisor == "thumbnail-backfill") | {id, priority, title, action, evidence}'
{
  "id": "sug_54a1acc96e2fbdad8622",
  "priority": 7,
  "title": "Verify 1 file whose content lacks a thumbnail",
  "action": {
    "bundle": null,
    "extractors": [
      {
        "config": {
          "size": 256
        },
        "name": "thumbnail"
      }
    ],
    "operation": "verify",
    "targets": [
      {
        "kind": "file",
        "path": "media/sunset.png"
      }
    ],
    "type": "scan"
  },
  "evidence": [
    {
      "detail": "png 800×600; blob_4ds75nnf2l2c6d5qatqu3vpzvy has no thumbnail",
      "path": "media/sunset.png"
    }
  ]
}
```

While the sunset has no thumbnail, it cannot lend one to another Blob
([below](#show-another-blobs-thumbnail)): a request to show it for the
video (`X` is the video's Blob, `Y` the sunset's) is refused, with what
to do (OPEN_QUESTIONS.md Q18).

```
$ X=blob_4jtoi6f3scnfkqwihhoscspwne
$ Y=blob_4ds75nnf2l2c6d5qatqu3vpzvy
$ curl -s -i -X PUT -H "$H" -H "content-type: application/json" -d "{\"blob\": \"$Y\"}" "$BASE/api/blobs/$X/thumbnail-override"
HTTP/1.1 409 Conflict
content-type: application/json
content-length: 167
date: Sun, 06 Dec 2026 10:04:29 GMT

{"error":"blob_4ds75nnf2l2c6d5qatqu3vpzvy has no thumbnail yet: Verify a file that holds it with the thumbnail extractor (\"with thumbnails\"), then set the override"}
```

Accepting the suggestion queues the Verify it proposes; scan 4 made the
thumbnail:

```
$ SUG=sug_54a1acc96e2fbdad8622
$ curl -s -X POST -H "$H" "$BASE/api/suggestions/$SUG/accept"
{"id":4,"public_id":"scan_dloqsucywaxba5okw7guxiunaa"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/scans/4" | jq "{advisor: .scan.advisor, targets: .scan.targets, extractors: .scan.extractors, counts: (.scan.summary.counts | {files_verified, extractor_runs, extractor_failures})}"
{
  "advisor": "thumbnail-backfill",
  "targets": [
    {
      "kind": "file",
      "path": "media/sunset.png"
    }
  ],
  "extractors": [
    {
      "config": "{\"size\":256}",
      "name": "thumbnail"
    }
  ],
  "counts": {
    "files_verified": 1,
    "extractor_runs": 1,
    "extractor_failures": 0
  }
}
$ curl -s -G -H "$H" --data-urlencode "path=media/sunset.png" "$BASE/api/location" | jq -c ".current | {path, blob, thumbnail}"
{"path":"media/sunset.png","blob":"blob_4ds75nnf2l2c6d5qatqu3vpzvy","thumbnail":{"blob":"blob_4ds75nnf2l2c6d5qatqu3vpzvy","name":"thumbnail-40896631abb6e18c.png","override":false}}
```

### Show another Blob's thumbnail

The video's own thumbnail is a frame of it. Show the sunset's instead,
for the video's content wherever it is:

```
$ curl -s -X PUT -H "$H" -H "content-type: application/json" -d "{\"blob\": \"$Y\"}" "$BASE/api/blobs/$X/thumbnail-override"
{}
$ curl -s -G -H "$H" --data-urlencode "path=media/clip.mp4" "$BASE/api/location" | jq -c ".current | {path, blob, thumbnail}"
{"path":"media/clip.mp4","blob":"blob_4jtoi6f3scnfkqwihhoscspwne","thumbnail":{"blob":"blob_4ds75nnf2l2c6d5qatqu3vpzvy","name":"thumbnail-40896631abb6e18c.png","override":true}}
$ curl -s -H "$H" "$BASE/api/blobs/$X" | jq "{thumbnail, thumbnail_override}"
{
  "thumbnail": {
    "blob": "blob_4ds75nnf2l2c6d5qatqu3vpzvy",
    "name": "thumbnail-40896631abb6e18c.png",
    "override": true
  },
  "thumbnail_override": "blob_4ds75nnf2l2c6d5qatqu3vpzvy"
}
$ curl -s -H "$H" "$BASE/api/history" | jq ".[0] | {kind, summary, changes}"
{
  "kind": "set_thumbnail_override",
  "summary": "Set the thumbnail of blob_4jtoi6f3scnfkqwihhoscspwne to that of blob_4ds75nnf2l2c6d5qatqu3vpzvy",
  "changes": [
    {
      "after": "blob_4ds75nnf2l2c6d5qatqu3vpzvy",
      "before": null,
      "entity": {
        "thumbnail_of": "blob_4jtoi6f3scnfkqwihhoscspwne"
      }
    }
  ]
}
```

Clearing the override shows the video's own thumbnail again:

```
$ curl -s -X DELETE -H "$H" "$BASE/api/blobs/$X/thumbnail-override"
{}
$ curl -s -G -H "$H" --data-urlencode "path=media/clip.mp4" "$BASE/api/location" | jq -c ".current | {path, blob, thumbnail}"
{"path":"media/clip.mp4","blob":"blob_4jtoi6f3scnfkqwihhoscspwne","thumbnail":{"blob":"blob_4jtoi6f3scnfkqwihhoscspwne","name":"thumbnail-40896631abb6e18c.png","override":false}}
$ curl -s -H "$H" "$BASE/api/history" | jq -c ".[0] | {kind, changes}"
{"kind":"clear_thumbnail_override","changes":[{"after":null,"before":"blob_4ds75nnf2l2c6d5qatqu3vpzvy","entity":{"thumbnail_of":"blob_4jtoi6f3scnfkqwihhoscspwne"}}]}
```

Content that the extractor makes no thumbnail of cannot be chosen, nor
can the Blob itself:

```
$ Z=blob_agnu4rw4vtvmiwvbjbvnswcc7e
$ curl -s -i -X PUT -H "$H" -H "content-type: application/json" -d "{\"blob\": \"$Z\"}" "$BASE/api/blobs/$X/thumbnail-override"
HTTP/1.1 409 Conflict
content-type: application/json
content-length: 143
date: Sun, 06 Dec 2026 10:04:31 GMT

{"error":"blob_agnu4rw4vtvmiwvbjbvnswcc7e has no thumbnail, and the thumbnail extractor makes none of its content (text); choose another Blob"}
$ curl -s -i -X PUT -H "$H" -H "content-type: application/json" -d "{\"blob\": \"$X\"}" "$BASE/api/blobs/$X/thumbnail-override"
HTTP/1.1 400 Bad Request
content-type: application/json
content-length: 124
date: Sun, 06 Dec 2026 10:04:31 GMT

{"error":"blob_4jtoi6f3scnfkqwihhoscspwne cannot show its own thumbnail as an override; clear the override to show its own"}
```

### Declare and check a bundle

Run against a server for another tree: `ROOT` is its root directory,
which holds the item `mirror/crab` of DESIGN.md §12.4 with random bytes
for content, two of its files over 1 MiB. The outputs are pasted from
that run.

```
$ cd "$ROOT/mirror/crab" && stat -c "%8s  %n" * && cd - > /dev/null
    2048  __ia_thumb.jpg
 3145728  crab.mp4
 1572864  crab.ogv
      62  crab_files.xml
      41  crab_meta.xml
```

Statements resolve paths from verified evidence only. After an Inventory
nothing is verified. [`GET /api/files`](#get-apifiles) says so before
anything is submitted: it lists every file below the directory with the
reason it would not resolve. A statement that declares the directory a
bundle is rejected; the error lists every line, and `failures` gives
them as data:

```
$ curl -s -H "$H" -H "content-type: application/json" -d '{"operation": "inventory", "targets": [{"path": "", "kind": "dir"}]}' "$BASE/api/scans"; echo
{"id":1,"public_id":"scan_igiruktbj3phxigqhgreegtke4"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -G -H "$H" --data-urlencode "path=mirror/crab" "$BASE/api/files" | jq -c "{total, unresolved, files: [.files[] | {path, reason}]}"
{"total":5,"unresolved":5,"files":[{"path":"__ia_thumb.jpg","reason":"occurrence_unidentified"},{"path":"crab.mp4","reason":"occurrence_unidentified"},{"path":"crab.ogv","reason":"occurrence_unidentified"},{"path":"crab_files.xml","reason":"occurrence_unidentified"},{"path":"crab_meta.xml","reason":"occurrence_unidentified"}]}
$ cat crab.jsonl
{"filestore_links": 1, "submitter": {"name": "curl", "version": "8", "configuration": "by hand"}, "base": "mirror/crab", "bundle": true}
{"path": "crab.mp4", "role": "original"}
{"path": "crab.ogv", "role": "derivative"}
{"path": "crab_meta.xml"}
{"path": "crab_files.xml"}
{"path": "__ia_thumb.jpg", "role": "thumbnail"}
$ curl -s -i -H "$H" -H "content-type: application/jsonl" --data-binary @crab.jsonl "$BASE/api/link-statements"; echo
HTTP/1.1 400 Bad Request
content-type: application/json
content-length: 1232
date: Thu, 10 Dec 2026 18:27:04 GMT

{"error":"the statement was rejected and nothing was recorded; 5 lines failed: line 2: occurrence_unidentified: the file at mirror/crab/crab.mp4 was never verified; line 3: occurrence_unidentified: the file at mirror/crab/crab.ogv was never verified; line 4: occurrence_unidentified: the file at mirror/crab/crab_meta.xml was never verified; line 5: occurrence_unidentified: the file at mirror/crab/crab_files.xml was never verified; line 6: occurrence_unidentified: the file at mirror/crab/__ia_thumb.jpg was never verified","failures":[{"line":2,"message":"the file at mirror/crab/crab.mp4 was never verified","path":"crab.mp4","reason":"occurrence_unidentified"},{"line":3,"message":"the file at mirror/crab/crab.ogv was never verified","path":"crab.ogv","reason":"occurrence_unidentified"},{"line":4,"message":"the file at mirror/crab/crab_meta.xml was never verified","path":"crab_meta.xml","reason":"occurrence_unidentified"},{"line":5,"message":"the file at mirror/crab/crab_files.xml was never verified","path":"crab_files.xml","reason":"occurrence_unidentified"},{"line":6,"message":"the file at mirror/crab/__ia_thumb.jpg was never verified","path":"__ia_thumb.jpg","reason":"occurrence_unidentified"}],"failures_total":5}
```

Verify the directory: every file now resolves, and no directory below
is left unlisted. Submit the statement again, here with a `request_id`;
the retry returns the stored result and declares nothing more. Each
line's `files` are the files that hold its Blob where the bundle occurs:

```
$ curl -s -H "$H" -H "content-type: application/json" -d '{"operation": "verify", "targets": [{"path": "mirror/crab", "kind": "dir"}]}' "$BASE/api/scans"; echo
{"id":2,"public_id":"scan_qwe54wztnaano6cn7flc6b4ojq"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -G -H "$H" --data-urlencode "path=mirror/crab" "$BASE/api/files" | jq -c "{total, unresolved, truncated, others, incomplete}"
{"total":5,"unresolved":0,"truncated":false,"others":0,"incomplete":[]}
$ curl -s -H "$H" -H "content-type: application/jsonl" --data-binary @crab.jsonl "$BASE/api/link-statements?request_id=crab-1" | jq .
{
  "bundle": true,
  "evaluated_seq": 2,
  "id": "stmt_kxnd5c6vozzmwz4bvecinjowee",
  "links": 5,
  "op": "op_z5bikxozyybf4ryjdzikwsyw7m",
  "replaces": null
}
$ curl -s -H "$H" -H "content-type: application/jsonl" --data-binary @crab.jsonl "$BASE/api/link-statements?request_id=crab-1" | jq -c .
{"bundle":true,"evaluated_seq":2,"id":"stmt_kxnd5c6vozzmwz4bvecinjowee","links":5,"op":"op_z5bikxozyybf4ryjdzikwsyw7m","replaces":null}
$ STMT=stmt_kxnd5c6vozzmwz4bvecinjowee
$ curl -s -H "$H" "$BASE/api/link-statements/$STMT" | jq "{status, base, evaluated_seq, links, lines: [.lines[] | {ordinal, path, role, blob, verified_in_scan, files}]}"
{
  "status": "current",
  "base": "mirror/crab",
  "evaluated_seq": 2,
  "links": 5,
  "lines": [
    {
      "ordinal": 0,
      "path": "crab.mp4",
      "role": "original",
      "blob": "blob_poqi6qyacf3lvge23rpxa3dida",
      "verified_in_scan": 2,
      "files": [
        "mirror/crab/crab.mp4"
      ]
    },
    {
      "ordinal": 1,
      "path": "crab.ogv",
      "role": "derivative",
      "blob": "blob_2llfkctnvkdo2uvvof3ehna7de",
      "verified_in_scan": 2,
      "files": [
        "mirror/crab/crab.ogv"
      ]
    },
    {
      "ordinal": 2,
      "path": "crab_meta.xml",
      "role": null,
      "blob": "blob_m6zo4ldcd3qxarbnaxvq4mz5sq",
      "verified_in_scan": 2,
      "files": [
        "mirror/crab/crab_meta.xml"
      ]
    },
    {
      "ordinal": 3,
      "path": "crab_files.xml",
      "role": null,
      "blob": "blob_v5iwq4wbv2okftfs6cgms7qyku",
      "verified_in_scan": 2,
      "files": [
        "mirror/crab/crab_files.xml"
      ]
    },
    {
      "ordinal": 4,
      "path": "__ia_thumb.jpg",
      "role": "thumbnail",
      "blob": "blob_y3aw4mhar6y2vopnbfjuztgkdu",
      "verified_in_scan": 2,
      "files": [
        "mirror/crab/__ia_thumb.jpg"
      ]
    }
  ]
}
```

Check the bundle where it was declared. A `verify` reads every file in
full, so every path is a verified match. The file's view marks the
bundle's link as applying there:

```
$ curl -s -H "$H" -H "content-type: application/json" -d "{\"operation\": \"verify\", \"targets\": [{\"path\": \"mirror/crab\", \"kind\": \"dir\"}], \"bundle\": \"$STMT\"}" "$BASE/api/scans"; echo
{"id":3,"public_id":"scan_nqbl3tmcmcixj6kz3llqpssvcm"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/scans/3" | jq .bundle_check
{
  "base": "mirror/crab",
  "checked_at": 1796927224907,
  "counts": {
    "added": 0,
    "changed": 0,
    "expected": 5,
    "missing": 0,
    "sample_match": 0,
    "unresolved": 0,
    "verified_match": 5
  },
  "dismissed": false,
  "newer_evidence": false,
  "operation": "verify",
  "publication_seq": 3,
  "scan": 3,
  "state": "intact"
}
$ curl -s -G -H "$H" --data-urlencode "path=mirror/crab/crab.mp4" "$BASE/api/location" | jq -c ".links[] | {statement, path, role, applies, bundle_base, state: .check.state}"
{"statement":"stmt_kxnd5c6vozzmwz4bvecinjowee","path":"crab.mp4","role":"original","applies":true,"bundle_base":"mirror/crab","state":"intact"}
```

Move the directory. The bundle has no location of its own: check it at
the new base. A `check` samples the two files over 1 MiB against their
Blobs, so it is `plausibly_intact`; a `verify` makes it `intact`:

```
$ mkdir -p "$ROOT/archive/ia" && mv "$ROOT/mirror/crab" "$ROOT/archive/ia/crab"
$ curl -s -H "$H" -H "content-type: application/json" -d "{\"operation\": \"check\", \"targets\": [{\"path\": \"archive/ia/crab\", \"kind\": \"dir\"}], \"bundle\": \"$STMT\"}" "$BASE/api/scans"; echo
{"id":4,"public_id":"scan_qtas5zda2r3v325jpwhv5m4qly"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/scans/4" | jq -c ".bundle_check | {base, operation, state, counts}"
{"base":"archive/ia/crab","operation":"check","state":"plausibly_intact","counts":{"added":0,"changed":0,"expected":5,"missing":0,"sample_match":2,"unresolved":0,"verified_match":3}}
$ curl -s -H "$H" -H "content-type: application/json" -d "{\"operation\": \"verify\", \"targets\": [{\"path\": \"archive/ia/crab\", \"kind\": \"dir\"}], \"bundle\": \"$STMT\"}" "$BASE/api/scans"; echo
{"id":5,"public_id":"scan_a7r7lsv3nhfywdcx7wajzr7oyu"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/scans/5" | jq -c ".bundle_check | {base, operation, state, counts}"
{"base":"archive/ia/crab","operation":"verify","state":"intact","counts":{"added":0,"changed":0,"expected":5,"missing":0,"sample_match":0,"unresolved":0,"verified_match":5}}
```

Delete a file: the bundle is damaged, and the report says which path is
missing and why:

```
$ cp "$ROOT/archive/ia/crab/crab_meta.xml" . && rm "$ROOT/archive/ia/crab/crab_meta.xml"
$ curl -s -H "$H" -H "content-type: application/json" -d "{\"operation\": \"check\", \"targets\": [{\"path\": \"archive/ia/crab\", \"kind\": \"dir\"}], \"bundle\": \"$STMT\"}" "$BASE/api/scans"; echo
{"id":6,"public_id":"scan_tpsrvkpq7ckw54mvfnnywsgq2e"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/bundle-checks/6" | jq "{state, counts, missing: [.report.paths[] | select(.outcome != \"verified_match\" and .outcome != \"sample_match\")]}"
{
  "state": "damaged",
  "counts": {
    "added": 0,
    "changed": 0,
    "expected": 5,
    "missing": 1,
    "sample_match": 2,
    "unresolved": 0,
    "verified_match": 2
  },
  "missing": [
    {
      "expected": "blob_m6zo4ldcd3qxarbnaxvq4mz5sq",
      "found": null,
      "kind": null,
      "outcome": "missing",
      "path": "crab_meta.xml",
      "reason": "crab_meta.xml is absent from a complete listing"
    }
  ]
}
```

Put it back and add a file the bundle does not list: intact, with one
added file. The statement shows the latest check at each base:

```
$ cp crab_meta.xml "$ROOT/archive/ia/crab/" && echo "seen on 2026-12-06" > "$ROOT/archive/ia/crab/notes.txt"
$ curl -s -H "$H" -H "content-type: application/json" -d "{\"operation\": \"verify\", \"targets\": [{\"path\": \"archive/ia/crab\", \"kind\": \"dir\"}], \"bundle\": \"$STMT\"}" "$BASE/api/scans"; echo
{"id":7,"public_id":"scan_y7r5x5uqkuqttbgiuj65xubvx4"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/bundle-checks/7" | jq "{state, counts, added: .report.added}"
{
  "state": "intact",
  "counts": {
    "added": 1,
    "changed": 0,
    "expected": 5,
    "missing": 0,
    "sample_match": 0,
    "unresolved": 0,
    "verified_match": 5
  },
  "added": [
    "notes.txt"
  ]
}
$ curl -s -H "$H" "$BASE/api/link-statements/$STMT" | jq -c ".checks[] | {base, scan, operation, state, added: .counts.added}"
{"base":"archive/ia/crab","scan":7,"operation":"verify","state":"intact","added":1}
{"base":"mirror/crab","scan":3,"operation":"verify","state":"intact","added":0}
```

Edit a file and Inventory the base. The check there now has
`newer_evidence`, and the `bundle-checks` advisor proposes a bundle
`check` of that base, whose action names the bundle. Accepting it queues
that scan, which finds the bundle damaged; with nothing changed since,
nothing more is proposed:

```
$ echo "<metadata><title>Crab, edited</title></metadata>" > "$ROOT/archive/ia/crab/crab_meta.xml"
$ curl -s -H "$H" -H "content-type: application/json" -d '{"operation": "inventory", "targets": [{"path": "archive/ia/crab", "kind": "dir", "depth": 0}]}' "$BASE/api/scans"; echo
{"id":8,"public_id":"scan_muuthko3qzhgrvmo7eljursjbq"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/link-statements" | jq -c ".[] | {id, links, checks: [.checks[] | {base, state, newer_evidence}]}"
{"id":"stmt_kxnd5c6vozzmwz4bvecinjowee","links":5,"checks":[{"base":"archive/ia/crab","state":"intact","newer_evidence":true},{"base":"mirror/crab","state":"intact","newer_evidence":false}]}
$ curl -s -H "$H" "$BASE/api/suggestions" | jq ".[] | select(.advisor == \"bundle-checks\") | {id, priority, title, action, evidence}"
{
  "id": "sug_5e2c89a9ad3981fc371f",
  "priority": 5,
  "title": "Check the bundle stmt_kxnd5c6v at /archive/ia/crab: its files changed since its latest check",
  "action": {
    "bundle": "stmt_kxnd5c6vozzmwz4bvecinjowee",
    "extractors": [],
    "operation": "check",
    "targets": [
      {
        "kind": "dir",
        "path": "archive/ia/crab"
      }
    ],
    "type": "scan"
  },
  "evidence": [
    {
      "detail": "changed in publication #8",
      "path": "archive/ia/crab/crab_meta.xml"
    }
  ]
}
$ SUG=sug_5e2c89a9ad3981fc371f
$ curl -s -H "$H" -H "content-type: application/json" -d "{\"request_id\": \"crab-2\"}" "$BASE/api/suggestions/$SUG/accept"; echo
{"id":9,"public_id":"scan_3txw5nrgyr4yndexxt4z5bt26q"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/scans/9" | jq -c "{advisor: .scan.advisor, bundle: .scan.bundle, check: (.bundle_check | {base, state, newer_evidence})}"
{"advisor":"bundle-checks","bundle":"stmt_kxnd5c6vozzmwz4bvecinjowee","check":{"base":"archive/ia/crab","state":"damaged","newer_evidence":false}}
$ curl -s -H "$H" "$BASE/api/bundle-checks/9" | jq -c ".report.paths[] | select(.outcome == \"changed\")"
{"expected":"blob_m6zo4ldcd3qxarbnaxvq4mz5sq","found":null,"kind":null,"outcome":"changed","path":"crab_meta.xml","reason":"the size differs"}
$ curl -s -H "$H" "$BASE/api/suggestions" | jq "[.[] | select(.advisor == \"bundle-checks\")] | length"
0
```

Check the bundle at the wrong directory, the parent of its base: every
path is missing there, and no scan will change that. Dismiss that
check: it stays, marked `dismissed`, and views stop showing the bundle
there. Dismissing it again changes nothing; undoing shows it again:

```
$ curl -s -H "$H" -H "content-type: application/json" -d "{\"operation\": \"check\", \"targets\": [{\"path\": \"archive/ia\", \"kind\": \"dir\"}], \"bundle\": \"$STMT\"}" "$BASE/api/scans"; echo
{"id":10,"public_id":"scan_faw44dt7yh7s4kpyfa4wpieuba"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/scans/10" | jq -c ".bundle_check | {base, state, counts, dismissed}"
{"base":"archive/ia","state":"damaged","counts":{"added":6,"changed":0,"expected":5,"missing":5,"sample_match":0,"unresolved":0,"verified_match":0},"dismissed":false}
$ curl -s -H "$H" -H "content-type: application/json" -d "{\"base\": \"archive/ia\", \"scan\": 10, \"request_id\": \"crab-3\"}" "$BASE/api/link-statements/$STMT/dismiss"; echo
{"op":"op_xf6gxxs6en4yqs4dtw7gbdvnou"}
$ curl -s -H "$H" "$BASE/api/link-statements" | jq -c ".[] | {id, checks: [.checks[] | {base, state, dismissed}]}"
{"id":"stmt_kxnd5c6vozzmwz4bvecinjowee","checks":[{"base":"archive/ia","state":"damaged","dismissed":true},{"base":"archive/ia/crab","state":"damaged","dismissed":false},{"base":"mirror/crab","state":"intact","dismissed":false}]}
$ curl -s -H "$H" -H "content-type: application/json" -d "{\"base\": \"archive/ia\", \"scan\": 10}" "$BASE/api/link-statements/$STMT/dismiss"; echo
{"op":null}
$ curl -s -H "$H" -H "content-type: application/json" -d "{\"base\": \"archive/ia\", \"request_id\": \"crab-4\"}" "$BASE/api/link-statements/$STMT/undo-dismiss"; echo
{"op":"op_kedxzyvi5t2ezfzg7drlx466yu"}
$ curl -s -H "$H" "$BASE/api/scans/10" | jq -c ".bundle_check | {base, state, dismissed}"
{"base":"archive/ia","state":"damaged","dismissed":false}
```

Withdraw the statement. It stays stored, and the history has every
operation:

```
$ curl -s -H "$H" -X POST "$BASE/api/link-statements/$STMT/withdraw"; echo
{}
$ curl -s -H "$H" "$BASE/api/link-statements"; echo
[]
$ curl -s -H "$H" "$BASE/api/link-statements?history=true" | jq -c ".[] | {id, status, withdrawn_at}"
{"id":"stmt_kxnd5c6vozzmwz4bvecinjowee","status":"withdrawn","withdrawn_at":1796927226663}
$ curl -s -H "$H" "$BASE/api/history" | jq -c ".[] | {kind, summary, changes}"
{"kind":"withdraw_link_statement","summary":"Withdrew bundle stmt_kxnd5c6vozzmwz4bvecinjowee","changes":[{"after":{"status":"withdrawn"},"before":{"status":"current"},"entity":"stmt_kxnd5c6vozzmwz4bvecinjowee"}]}
{"kind":"undo_bundle_check_dismissal","summary":"Undid the dismissal of the check of bundle stmt_kxnd5c6vozzmwz4bvecinjowee at archive/ia (scan #10)","changes":[{"after":null,"before":{"scan":10},"entity":{"base":"archive/ia","bundle":"stmt_kxnd5c6vozzmwz4bvecinjowee"}}]}
{"kind":"dismiss_bundle_check","summary":"Dismissed the check of bundle stmt_kxnd5c6vozzmwz4bvecinjowee at archive/ia (scan #10)","changes":[{"after":{"scan":10},"before":null,"entity":{"base":"archive/ia","bundle":"stmt_kxnd5c6vozzmwz4bvecinjowee"}}]}
{"kind":"submit_link_statement","summary":"Declared bundle stmt_kxnd5c6vozzmwz4bvecinjowee with 5 links at mirror/crab","changes":[{"after":{"base":"mirror/crab","bundle":true,"evaluated_seq":2,"links":5,"manifest":null,"observed_since":null,"replaces":null,"submitter":{"configuration":"by hand","name":"curl","version":"8"}},"before":null,"entity":"stmt_kxnd5c6vozzmwz4bvecinjowee"}]}
```

### Make a file list a manifest and link to its records

Run from the repository, which holds `examples/converters/ia_files.py`,
against a server for another tree: `ROOT` is its root directory, which
holds the item `mirror/crab` of DESIGN.md §12.4 with random bytes for the
video files, a small SQLite database, and a `crab_files.xml` that lists
them as Archive.org does, with their real sizes and checksums. `uv` had
the converter's Python and its dependency, pydantic, cached; on a first
run it downloads them, within the converter's deadline. The outputs are
pasted from that run.

```
$ cd "$ROOT/mirror/crab" && stat -c "%8s  %n" * && cd - > /dev/null
    2048  __ia_thumb.jpg
 3145728  crab.mp4
 1572864  crab.ogv
      70  crab_archive.torrent
    1838  crab_files.xml
    8192  crab_meta.sqlite
     172  crab_meta.xml
$ sed -n '1,10p;/"crab_files.xml"/,$p' "$ROOT/mirror/crab/crab_files.xml"
<?xml version="1.0" encoding="UTF-8"?>
<files>
  <file name="crab.mp4" source="original">
    <mtime>1701388800</mtime>
    <size>3145728</size>
    <md5>39b6d0414e7f8f444f1d14ecca03988e</md5>
    <crc32>38950a9f</crc32>
    <sha1>f4e95dbf06b6d04784fc5665d17cebf909581cee</sha1>
    <format>MPEG4</format>
  </file>
  <file name="crab_files.xml" source="original">
    <format>Metadata</format>
  </file>
</files>
```

Register the converter, as version `2`: the example's text changed when
it pinned its Python version, and a changed script is a new version.
Registering runs nothing; the catalog keeps the text, which
`GET /api/converters/{name}/{version}` gives back:

```
$ jq -n --rawfile script examples/converters/ia_files.py '{name: "ia-files", version: "2", script: $script, request_id: "ia-1"}' | curl -s -H "$H" -H "content-type: application/json" -d @- "$BASE/api/converters"; echo
{"name":"ia-files","op":"op_ux7ods6hzchhjcymq7uz5l476q","version":"2"}
$ curl -s -H "$H" "$BASE/api/converters" | jq -c '.[]'
{"bytes":2970,"created_at":1796942143228,"manifests":0,"name":"ia-files","op":"op_ux7ods6hzchhjcymq7uz5l476q","version":"2"}
$ curl -s -H "$H" "$BASE/api/converters/ia-files/2" | jq -r .script | head -4
# /// script
# requires-python = "==3.12.*"
# dependencies = ["pydantic==2.14.4"]
# ///
```

Verify the item, asking for its file list to be rendered by the
converter. The converter runs once, on the open file, and the manifest's
identity names it; the file list's path leads to the manifest:

```
$ curl -s -H "$H" -H "content-type: application/json" -d '{"operation": "verify", "targets": [{"path": "mirror/crab", "kind": "dir"}, {"path": "mirror/crab/crab_files.xml", "kind": "file", "manifests": [{"converter": "ia-files", "version": "2"}]}]}' "$BASE/api/scans"; echo
{"id":1,"public_id":"scan_5ozaov6v4zdslbpb7q5h6pdgzy"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/scans/1" | jq -c '{outcome: .scan.outcome, counts: (.scan.summary.counts | {files_verified, extractor_runs, extractor_failures, manifests}), manifests: .scan.policy.manifests, diagnostics}'
{"outcome":"succeeded","counts":{"files_verified":7,"extractor_runs":1,"extractor_failures":0,"manifests":1},"manifests":[{"config":"{}","kind":"converter","name":"ia-files","version":"2"}],"diagnostics":[]}
$ curl -s -G -H "$H" --data-urlencode "path=mirror/crab/crab_files.xml" "$BASE/api/manifests" | jq .
{
  "limit": 2000,
  "manifests": [
    {
      "blob": "blob_dkyuqmboirk2pnzcfecik53qjy",
      "config": "{}",
      "converter": {
        "name": "ia-files",
        "version": "2"
      },
      "created_at": 1796942144647,
      "id": "manifest_ljokkyouovdjqf7la33nz5d2aq",
      "kind": "converter",
      "name": "ia-files",
      "paths": [
        "mirror/crab/crab_files.xml"
      ],
      "records": 7,
      "scan": 1,
      "version": "2"
    }
  ],
  "offset": 0,
  "total": 1
}
```

The records, one per `<file>`, as the converter printed them: a page,
each with the links that name it (none yet), those whose `source` is
`"derivative"`, those whose text contains `Metadata`, a malformed path,
and, with `select`, one element of each record instead of the records:

```
$ M=$(curl -s -G -H "$H" --data-urlencode "path=mirror/crab/crab_files.xml" "$BASE/api/manifests" | jq -r ".manifests[0].id")
$ curl -s -H "$H" "$BASE/api/manifests/$M/records?limit=2" | jq -c '{manifest, total, offset, limit}, .records[]'
{"manifest":"manifest_ljokkyouovdjqf7la33nz5d2aq","total":7,"offset":0,"limit":2}
{"ordinal":0,"data":{"name":"crab.mp4","source":"original","format":"MPEG4","mtime":1701388800,"size":3145728,"md5":"39b6d0414e7f8f444f1d14ecca03988e","crc32":"38950a9f","sha1":"f4e95dbf06b6d04784fc5665d17cebf909581cee"},"links":[],"links_total":0}
{"ordinal":1,"data":{"name":"crab.ogv","source":"derivative","format":"Ogg Video","original":"crab.mp4","mtime":1701388860,"size":1572864,"md5":"70301f341366b7bb297a26fdbad9fcd5","crc32":"8c8a5e65","sha1":"b67a43516be016fcd89ed63cfde055f22c903f48"},"links":[],"links_total":0}
$ curl -s -G -H "$H" --data-urlencode 'path=$.source' --data-urlencode 'equals="derivative"' "$BASE/api/manifests/$M/records" | jq -c '{total, records}'
{"total":1,"records":[{"ordinal":1,"data":{"name":"crab.ogv","source":"derivative","format":"Ogg Video","original":"crab.mp4","mtime":1701388860,"size":1572864,"md5":"70301f341366b7bb297a26fdbad9fcd5","crc32":"8c8a5e65","sha1":"b67a43516be016fcd89ed63cfde055f22c903f48"},"links":[],"links_total":0}]}
$ curl -s -G -H "$H" --data-urlencode 'contains=Metadata' "$BASE/api/manifests/$M/records" | jq -c '{total, names: [.records[] | .data.name]}'
{"total":3,"names":["crab_meta.xml","crab_meta.sqlite","crab_files.xml"]}
$ curl -s -G -H "$H" --data-urlencode 'path=$.files[' "$BASE/api/manifests/$M/records"; echo
{"error":"\"$.files[\" is not a JSON path: an array index that is not a number, `#`, or `#-N` at offset 7"}
$ curl -s -G -H "$H" --data-urlencode 'select=$.original' --data-urlencode 'limit=3' "$BASE/api/manifests/$M/records" | jq -c '{total, records, values}'
{"total":7,"records":[],"values":[{"ordinal":0,"found":false,"value":null},{"ordinal":1,"found":true,"value":"crab.mp4"},{"ordinal":2,"found":false,"value":null}]}
```

Declare the item a bundle that names the manifest, its lines pointing at
the records that describe the files, and the derivative's line at the
entry that names its original. A record that does not exist and an entry
that resolves to nothing reject the statement. Each line then carries the
value it names, the whole record or the entry:

```
$ cat crab-bad.jsonl
{"filestore_links": 1, "manifest": "manifest_ljokkyouovdjqf7la33nz5d2aq", "submitter": {"name": "curl", "version": "8", "configuration": "by hand"}, "base": "mirror/crab", "bundle": true}
{"path": "crab.mp4", "record": 0, "entry": "$.sha256", "role": "original"}
{"path": "crab_files.xml", "record": 7}
$ curl -s -H "$H" -H "content-type: application/jsonl" --data-binary @crab-bad.jsonl "$BASE/api/link-statements" | jq .
{
  "error": "the statement was rejected and nothing was recorded; 2 lines failed: line 2: entry_unresolved: $.sha256 names nothing in record 0; line 3: unknown_record: the manifest has 7 records, numbered from 0; record 7 does not exist",
  "failures": [
    {
      "line": 2,
      "message": "$.sha256 names nothing in record 0",
      "path": "crab.mp4",
      "reason": "entry_unresolved"
    },
    {
      "line": 3,
      "message": "the manifest has 7 records, numbered from 0; record 7 does not exist",
      "path": "crab_files.xml",
      "reason": "unknown_record"
    }
  ],
  "failures_total": 2
}
$ cat crab.jsonl
{"filestore_links": 1, "manifest": "manifest_ljokkyouovdjqf7la33nz5d2aq", "submitter": {"name": "curl", "version": "8", "configuration": "by hand"}, "base": "mirror/crab", "bundle": true}
{"path": "crab.mp4", "record": 0, "role": "original"}
{"path": "crab.ogv", "record": 1, "entry": "$.original", "role": "derivative"}
{"path": "__ia_thumb.jpg", "record": 2, "role": "thumbnail"}
{"path": "crab_meta.xml", "record": 3}
{"path": "crab_meta.sqlite", "record": 4}
{"path": "crab_archive.torrent", "record": 5}
{"path": "crab_files.xml", "record": 6}
$ curl -s -H "$H" -H "content-type: application/jsonl" --data-binary @crab.jsonl "$BASE/api/link-statements?request_id=crab-1" | jq -c .
{"bundle":true,"evaluated_seq":1,"id":"stmt_xkq2t4xwhbdxoib7esufto6da4","links":7,"op":"op_4cst6qfnpvmuwkk2sp5zpa3mmu","replaces":null}
$ STMT=$(curl -s -H "$H" "$BASE/api/link-statements" | jq -r ".[0].id")
$ curl -s -H "$H" "$BASE/api/link-statements/$STMT" | jq -c '{bundle, manifest, links}, (.lines[] | {path, record, entry, value_omitted, value})'
{"bundle":true,"manifest":"manifest_ljokkyouovdjqf7la33nz5d2aq","links":7}
{"path":"crab.mp4","record":0,"entry":null,"value_omitted":false,"value":{"name":"crab.mp4","source":"original","format":"MPEG4","mtime":1701388800,"size":3145728,"md5":"39b6d0414e7f8f444f1d14ecca03988e","crc32":"38950a9f","sha1":"f4e95dbf06b6d04784fc5665d17cebf909581cee"}}
{"path":"crab.ogv","record":1,"entry":"$.original","value_omitted":false,"value":"crab.mp4"}
{"path":"__ia_thumb.jpg","record":2,"entry":null,"value_omitted":false,"value":{"name":"__ia_thumb.jpg","source":"original","format":"Item Tile","mtime":1701388920,"size":2048,"md5":"6202fb6471e1c2e280b8e98d5f6351f0","crc32":"426d5b05","sha1":"d06f6039ff438838b55e4c42a45401db0a7a4f37"}}
{"path":"crab_meta.xml","record":3,"entry":null,"value_omitted":false,"value":{"name":"crab_meta.xml","source":"original","format":"Metadata","mtime":1701388980,"size":172,"md5":"b78cf4acee4a88b136e97d4d6cc79806","crc32":"0ddddbf3","sha1":"0f25cb66a3075bee38cb41fec4e5ee04677c9cdd"}}
{"path":"crab_meta.sqlite","record":4,"entry":null,"value_omitted":false,"value":{"name":"crab_meta.sqlite","source":"original","format":"Metadata","mtime":1701389040,"size":8192,"md5":"62204defae726a4c63099406c7cb6bed","crc32":"46e89836","sha1":"294ab199510982a9772f8415837f1fd60c7f0b3e"}}
{"path":"crab_archive.torrent","record":5,"entry":null,"value_omitted":false,"value":{"name":"crab_archive.torrent","source":"metadata","format":"Archive BitTorrent","mtime":1701389100,"size":70,"md5":"4b0bbb15d9fca36efd8823584e424b62","crc32":"6d5fceb3","sha1":"ddc5d141736da554999912ba596a8882d32245c1"}}
{"path":"crab_files.xml","record":6,"entry":null,"value_omitted":false,"value":{"name":"crab_files.xml","source":"original","format":"Metadata"}}
```

The video's Blob shows its link with the entry's value. The file list's
own Blob has the manifest; it is linked to the bundle only by its own
line. The statements that name the manifest, and a page of its records,
give the links from the manifest's side, with the files that hold each
linked Blob:

```
$ B=$(curl -s -G -H "$H" --data-urlencode "path=mirror/crab/crab.ogv" "$BASE/api/location" | jq -r .current.blob)
$ curl -s -H "$H" "$BASE/api/blobs/$B" | jq '.links[] | {statement, bundle, manifest, path, role, record, entry, value}'
{
  "statement": "stmt_xkq2t4xwhbdxoib7esufto6da4",
  "bundle": true,
  "manifest": "manifest_ljokkyouovdjqf7la33nz5d2aq",
  "path": "crab.ogv",
  "role": "derivative",
  "record": 1,
  "entry": "$.original",
  "value": "crab.mp4"
}
$ curl -s -G -H "$H" --data-urlencode "path=mirror/crab/crab_files.xml" "$BASE/api/location" | jq -c '{manifests: [.manifests[] | {id, kind, name, version, records}], links: [.links[] | {statement, record, applies}]}'
{"manifests":[{"id":"manifest_ljokkyouovdjqf7la33nz5d2aq","kind":"converter","name":"ia-files","version":"2","records":7}],"links":[{"statement":"stmt_xkq2t4xwhbdxoib7esufto6da4","record":6,"applies":true}]}
$ curl -s -H "$H" "$BASE/api/link-statements?manifest=$M" | jq -c '.[] | {id, bundle, manifest, links}'
{"id":"stmt_xkq2t4xwhbdxoib7esufto6da4","bundle":true,"manifest":"manifest_ljokkyouovdjqf7la33nz5d2aq","links":7}
$ curl -s -H "$H" "$BASE/api/manifests/$M/records?limit=2" | jq -c '(.records[] | {ordinal, links_total, links}), {links_to_manifest_total}'
{"ordinal":0,"links_total":1,"links":[{"statement":"stmt_xkq2t4xwhbdxoib7esufto6da4","bundle":true,"ordinal":0,"blob":"blob_dxeoub4vqcxspu2wsazewvi64m","path":"crab.mp4","entry":null,"role":"original","paths":["mirror/crab/crab.mp4"]}]}
{"ordinal":1,"links_total":1,"links":[{"statement":"stmt_xkq2t4xwhbdxoib7esufto6da4","bundle":true,"ordinal":1,"blob":"blob_ymtzdpt3bse3k3llyzhoqvbj3m","path":"crab.ogv","entry":"$.original","role":"derivative","paths":["mirror/crab/crab.ogv"]}]}
{"links_to_manifest_total":0}
```

Check the bundle: the check reads no manifest records, and the converter
does not run again for content that has its manifest. The history has
both operations:

```
$ curl -s -H "$H" -H "content-type: application/json" -d "{\"operation\": \"verify\", \"targets\": [{\"path\": \"mirror/crab\", \"kind\": \"dir\"}], \"bundle\": \"$STMT\"}" "$BASE/api/scans"; echo
{"id":2,"public_id":"scan_2er4e2vnnwj37xlzq7n2nprjjq"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/scans/2" | jq -c '{extractor_runs: .scan.summary.counts.extractor_runs, check: (.bundle_check | {base, state, counts})}'
{"extractor_runs":0,"check":{"base":"mirror/crab","state":"intact","counts":{"added":0,"changed":0,"expected":7,"missing":0,"sample_match":0,"unresolved":0,"verified_match":7}}}
$ curl -s -H "$H" "$BASE/api/history" | jq -c '.[] | {kind, summary, changes}'
{"kind":"submit_link_statement","summary":"Declared bundle stmt_xkq2t4xwhbdxoib7esufto6da4 with 7 links at mirror/crab","changes":[{"after":{"base":"mirror/crab","bundle":true,"evaluated_seq":1,"links":7,"manifest":"manifest_ljokkyouovdjqf7la33nz5d2aq","observed_since":null,"replaces":null,"submitter":{"configuration":"by hand","name":"curl","version":"8"}},"before":null,"entity":"stmt_xkq2t4xwhbdxoib7esufto6da4"}]}
{"kind":"register_converter","summary":"Registered converter ia-files version 2 (2970 bytes)","changes":[{"after":{"bytes":2970,"lines":82},"before":null,"entity":{"converter":"ia-files","version":"2"}}]}
```

A sidecar: `media/` holds a video, `talk.mp4`, and `talk.info.json`, a
JSON document about it. Verify the directory, rendering the sidecar with
`json`; the scan's view lists the manifest it made. The `sidecar-links`
advisor then proposes linking the video to the sidecar's manifest, a
manifest of one record whose name extends the video's. Accepting submits
the statement, with the advisor as its submitter, and the history says
whose suggestion it was. The pair is not proposed again, and accepting
the same suggestion again (with another request ID) is 409:

```
$ curl -s -H "$H" -H "content-type: application/json" -d '{"operation": "verify", "targets": [{"path": "media", "kind": "dir"}, {"path": "media/talk.info.json", "kind": "file", "manifests": [{"extractor": "json"}]}]}' "$BASE/api/scans"; echo
{"id":3,"public_id":"scan_vfiaz4mjdcimvrglisl5jnldqe"}
$ while curl -s -H "$H" "$BASE/api/status" | jq -e ".busy != null or (.queued | length > 0)" > /dev/null; do sleep 0.5; done
$ curl -s -H "$H" "$BASE/api/scans/3" | jq -c '{outcome: .scan.outcome, manifests: [.manifests[] | {id, name, records, paths}], manifests_total}'
{"outcome":"succeeded","manifests":[{"id":"manifest_lk5dn3azi7lnwaklmzzhnsjka4","name":"json","records":1,"paths":["media/talk.info.json"]}],"manifests_total":1}
$ curl -s -H "$H" "$BASE/api/suggestions" | jq '.[] | select(.advisor == "sidecar-links") | {id, priority, title, action, evidence}'
{
  "id": "sug_5de45b045576bcc503c6",
  "priority": 6,
  "title": "Link 1 sidecar in /media to the file it describes",
  "action": {
    "statements": [
      {
        "base": "media",
        "blob": "blob_eefj33nr3ucfhkbjx5nygvriyu",
        "manifest": "manifest_lk5dn3azi7lnwaklmzzhnsjka4",
        "path": "talk.mp4",
        "sidecar": "talk.info.json"
      }
    ],
    "type": "link_statements"
  },
  "evidence": [
    {
      "detail": "described by talk.info.json beside it, a manifest of one record (json), manifest_lk5dn3azi7lnwaklmzzhnsjka4",
      "path": "media/talk.mp4"
    }
  ]
}
$ SUG=$(curl -s -H "$H" "$BASE/api/suggestions" | jq -r '.[] | select(.advisor == "sidecar-links") | .id')
$ curl -s -H "$H" -H "content-type: application/json" -d '{"request_id": "sidecar-1"}' "$BASE/api/suggestions/$SUG/accept" | jq -c .
{"statements":[{"bundle":false,"evaluated_seq":3,"id":"stmt_7mkfzdjfyz4iftui2auwbntqee","links":1,"op":"op_u2or33yzjlibejyak4by5q5hla","replaces":null}]}
$ curl -s -G -H "$H" --data-urlencode "path=media/talk.mp4" "$BASE/api/location" | jq -c '.links[] | {statement, manifest, submitter, base, record, entry, value}'
{"statement":"stmt_7mkfzdjfyz4iftui2auwbntqee","manifest":"manifest_lk5dn3azi7lnwaklmzzhnsjka4","submitter":{"name":"sidecar-links","version":"1","configuration":"a manifest of one record held by a verified file, linked as a whole to the one verified file beside it whose name its name extends"},"base":"media","record":null,"entry":null,"value":null}
$ curl -s -H "$H" "$BASE/api/history" | jq -c '.[0] | {kind, advisor, summary}'
{"kind":"submit_link_statement","advisor":"sidecar-links","summary":"Declared statement stmt_7mkfzdjfyz4iftui2auwbntqee with 1 link at media"}
$ curl -s -H "$H" "$BASE/api/suggestions" | jq '[.[] | select(.advisor == "sidecar-links")] | length'
0
$ curl -s -H "$H" -H "content-type: application/json" -d '{"request_id": "sidecar-2"}' "$BASE/api/suggestions/$SUG/accept" | jq -c .
{"error":"this suggestion is no longer offered: the catalog changed since it was computed; review the current suggestions"}
```

Stop the server. The command line lists the converter, and a rebuild of
the projection leaves the manifest, which is evidence, as it was:

```
$ filestore converter list --catalog "$CATALOG"
ia-files 2  2970 bytes, 1 manifest(s), registered 2026-12-10 22:35 UTC (op_ux7ods6hzchhjcymq7uz5l476q)
$ filestore rebuild --catalog "$CATALOG"
rebuilt 13 occurrences and 1 bundle checks in 7.86ms; identical to the incremental projection
```
