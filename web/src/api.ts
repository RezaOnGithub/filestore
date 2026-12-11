import type {
  BlobDetail,
  BlobRow,
  BundleCheckDetail,
  Converter,
  ConverterDetail,
  DirView,
  Entry,
  ExtractorRequest,
  FilesBelow,
  Hierarchy,
  LineageSummary,
  LineageView,
  LocationDetail,
  Manifest,
  ManifestPage,
  ManifestRequest,
  OpView,
  Operation,
  RecordQuery,
  RecordsPage,
  ScanDetail,
  ScanView,
  ServerStatus,
  Statement,
  StatementDetail,
  StatementFailure,
  Suggestion,
  TagTargets,
  Target,
  TreeNode,
} from "./types";
import { parseExact } from "./util";

export class ApiError extends Error {
  status: number;
  /** The error body, `{"error": …}`, with any extension (a rejected statement's `failures`). */
  data: Record<string, unknown> | null;
  constructor(status: number, message: string, data: Record<string, unknown> | null = null) {
    super(message);
    this.status = status;
    this.data = data;
  }

  /**
   * The server was stopping and did nothing: a 409 whose message begins
   * "the server is stopping", as doc/API.md documents it. Not a conflict
   * of the user's making: the request can be sent again after the
   * restart.
   */
  get stopping(): boolean {
    return this.status === 409 && this.message.startsWith("the server is stopping");
  }

  /** A rejected link statement's failing lines (the first 1,000) and their total. */
  get failures(): { failures: StatementFailure[]; total: number } | null {
    const f = this.data?.failures;
    return Array.isArray(f) ? { failures: f as StatementFailure[], total: Number(this.data?.failures_total ?? f.length) } : null;
  }
}

const TOKEN_KEY = "filestore.token";
/** The token, for when localStorage is unavailable. */
let memoryToken: string | null = null;

function token(): string | null {
  try {
    return localStorage.getItem(TOKEN_KEY) ?? memoryToken;
  } catch {
    return memoryToken;
  }
}

function storeToken(t: string) {
  memoryToken = t;
  try {
    localStorage.setItem(TOKEN_KEY, t);
  } catch {
    // Kept in memory for this page only.
  }
}

/** Headers carrying token `t`. Throws a TypeError if `t` cannot be sent. */
function authHeaders(t: string | null): Headers {
  const h = new Headers();
  if (t) h.set("authorization", `Bearer ${t}`);
  return h;
}

/**
 * Take the access token from the URL fragment (`#token=…`, as in the URL
 * that `filestore serve` prints) and remove it from the address bar,
 * leaving the rest of the fragment. Returns it, or null if there was none.
 * The token is not used until `adoptToken` has tried it.
 */
export function takeTokenFromUrl(): string | null {
  const params = new URLSearchParams(location.hash.slice(1));
  const t = params.get("token");
  if (t === null) return null;
  params.delete("token");
  const rest = params.toString();
  history.replaceState(history.state, "", rest ? `#${rest}` : location.pathname + location.search);
  return t;
}

/**
 * Try a token from the URL against the server and keep it, replacing the
 * stored one, only if the server accepts it. A refused or unusable token
 * leaves the stored one in place, so that a link to `/#token=<anything>`
 * cannot log the user out. Returns whether it was kept.
 */
export async function adoptToken(t: string): Promise<boolean> {
  try {
    const res = await fetch("/api/status", { headers: authHeaders(t) });
    if (!res.ok) return false;
  } catch {
    return false;
  }
  storeToken(t);
  return true;
}

let unauthorized = () => {};

/** Set what happens when the server refuses a request for lack of the access token. */
export function onUnauthorized(f: () => void) {
  unauthorized = f;
}

/** A body that is not JSON: its bytes and media type. */
interface RawBody {
  body: Blob;
  type: string;
}

/**
 * The requests that wait for the worker, at most this many at a time: a
 * browser keeps six connections to a server, and requests waiting behind
 * a scan hold theirs until it ends. Two stay free for the status poll and
 * for cancelling the scan, which never wait (`unlimited`).
 */
const SLOTS = 4;
let inFlight = 0;
const queued: { go(): void; signal?: AbortSignal }[] = [];

function unlimited(url: string): boolean {
  return url === "/api/status" || /^\/api\/scans\/\d+\/cancel$/.test(url);
}

function aborted(): DOMException {
  return new DOMException("the request was aborted", "AbortError");
}

/** Wait for a slot; an aborted wait leaves the queue. */
function slot(signal?: AbortSignal): Promise<void> {
  if (signal?.aborted) return Promise.reject(aborted());
  if (inFlight < SLOTS) {
    inFlight++;
    return Promise.resolve();
  }
  return new Promise((resolve, reject) => {
    const entry = {
      signal,
      go: () => {
        signal?.removeEventListener("abort", onAbort);
        inFlight++;
        resolve();
      },
    };
    const onAbort = () => {
      const i = queued.indexOf(entry);
      if (i >= 0) queued.splice(i, 1);
      reject(aborted());
    };
    signal?.addEventListener("abort", onAbort, { once: true });
    queued.push(entry);
  });
}

function free() {
  inFlight--;
  queued.shift()?.go();
}

/** Send a request with the stored token. */
async function send(method: string, url: string, body?: unknown, raw?: RawBody, signal?: AbortSignal): Promise<Response> {
  let headers: Headers;
  try {
    headers = authHeaders(token());
  } catch {
    // A stored token that cannot be sent in a header is no token at all.
    unauthorized();
    throw new ApiError(401, "the stored access token cannot be used");
  }
  const init: RequestInit = { method, headers, signal };
  if (raw) {
    init.body = raw.body;
    headers.set("content-type", raw.type);
  } else if (body !== undefined) {
    init.body = JSON.stringify(body);
    headers.set("content-type", "application/json");
  }
  let res: Response;
  try {
    res = await fetch(url, init);
  } catch (e) {
    if (signal?.aborted) throw e;
    // One retry on a network failure. Mutations carry a request ID, so a
    // retry of a committed command returns the original result.
    res = await fetch(url, init);
  }
  if (res.status === 401) unauthorized();
  return res;
}

/**
 * A request, in a slot unless it never waits. Only reads take `signal`:
 * a view aborts the read it no longer needs, which frees its connection;
 * a mutation is never aborted.
 */
async function request<T>(method: string, url: string, body?: unknown, raw?: RawBody, exact = false, signal?: AbortSignal): Promise<T> {
  const limited = !unlimited(url);
  if (limited) await slot(signal);
  try {
    const res = await send(method, url, body, raw, signal);
    const text = await res.text();
    const data = text ? (exact && res.ok ? parseExact(text) : JSON.parse(text)) : null;
    if (!res.ok) throw new ApiError(res.status, data?.error ?? res.statusText, data);
    return data as T;
  } finally {
    if (limited) free();
  }
}

/** GET a view; `signal` aborts it. */
function get<T>(url: string, signal?: AbortSignal): Promise<T> {
  return request<T>("GET", url, undefined, undefined, false, signal);
}

/**
 * GET a view that carries JSON values as stored, manifest records or the
 * values links name: numbers that JavaScript would change are kept as
 * `RawNumber`s (`parseExact`).
 */
function exactly<T>(url: string, signal?: AbortSignal): Promise<T> {
  return request<T>("GET", url, undefined, undefined, true, signal);
}

/** A file that the API serves as itself, such as an artifact. */
async function file(url: string): Promise<Blob> {
  await slot();
  try {
    const res = await send("GET", url);
    if (!res.ok) {
      const data = await res.json().catch(() => null);
      throw new ApiError(res.status, data?.error ?? res.statusText);
    }
    return await res.blob();
  } finally {
    free();
  }
}

/** A statement as the server accepted it. */
export interface AcceptedStatement {
  id: string;
  op: string;
  bundle: boolean;
  links: number;
  evaluated_seq: number | null;
  replaces: string | null;
}

const q = (params: Record<string, string | number | boolean | undefined>) =>
  new URLSearchParams(
    Object.entries(params)
      .filter(([, v]) => v !== undefined && v !== false)
      .map(([k, v]) => [k, String(v)]),
  ).toString();

const rid = () => crypto.randomUUID();

/** The largest JSON body the server takes (Axum's default), but for converters and statements. */
export const BODY_LIMIT = 2 << 20;

/** The body of a Verify that renders each of `paths` as a manifest. */
export function treatBody(paths: string[], manifest: ManifestRequest) {
  return {
    operation: "verify",
    targets: paths.map((path) => ({ path, kind: "file", manifests: [manifest] })),
    request_id: rid(),
  };
}

/** The size in bytes of a value as a JSON body. */
export function bodySize(body: unknown): number {
  return new TextEncoder().encode(JSON.stringify(body)).length;
}

export const api = {
  status: () => request<ServerStatus>("GET", "/api/status"),
  tree: (path: string, signal?: AbortSignal) => get<TreeNode[]>(`/api/tree?${q({ path })}`, signal),
  dir: (path: string, history: boolean, signal?: AbortSignal) => get<DirView>(`/api/dir?${q({ path, history })}`, signal),
  location: (path: string, signal?: AbortSignal) => exactly<LocationDetail>(`/api/location?${q({ path })}`, signal),
  search: (text: string, signal?: AbortSignal) => get<Entry[]>(`/api/search?${q({ q: text })}`, signal),
  blobs: (filter: string, text: string, signal?: AbortSignal) => get<BlobRow[]>(`/api/blobs?${q({ filter, q: text || undefined })}`, signal),
  blob: (id: string, signal?: AbortSignal) => exactly<BlobDetail>(`/api/blobs/${id}`, signal),
  /** An artifact of a Blob, such as its thumbnail, as named in a view. */
  artifact: (blob: string, name: string) => file(`/api/blobs/${encodeURIComponent(blob)}/artifacts/${encodeURIComponent(name)}`),
  /** Every file holding Blob `blob` shows the thumbnail of Blob `from`. */
  setThumbnailOverride: (blob: string, from: string) =>
    request<object>("PUT", `/api/blobs/${encodeURIComponent(blob)}/thumbnail-override`, { blob: from }),
  clearThumbnailOverride: (blob: string) => request<object>("DELETE", `/api/blobs/${encodeURIComponent(blob)}/thumbnail-override`),
  scans: (signal?: AbortSignal) => get<ScanView[]>("/api/scans", signal),
  scan: (id: number, signal?: AbortSignal) => get<ScanDetail>(`/api/scans/${id}`, signal),
  /** `extractors` only for a Verify; Inventory and Check never send any. `bundle`: check that bundle at the one target. */
  submitScan: (operation: Operation, targets: Target[], extractors?: ExtractorRequest[], bundle?: string) =>
    request<{ id: number; public_id: string }>("POST", "/api/scans", {
      operation,
      targets,
      extractors: operation === "verify" && extractors?.length ? extractors : undefined,
      bundle,
      request_id: rid(),
    }),
  cancelScan: (id: number) => request<{ cancelled: string }>("POST", `/api/scans/${id}/cancel`),
  suggestions: (signal?: AbortSignal) => get<Suggestion[]>("/api/suggestions", signal),
  /** Accept a scan suggestion (the scan it queued) or a link suggestion (the statements it submitted). */
  acceptSuggestion: (id: string) =>
    request<{ id: number; public_id: string } | { statements: AcceptedStatement[] }>("POST", `/api/suggestions/${id}/accept`, { request_id: rid() }),
  tags: (signal?: AbortSignal) => get<Hierarchy[]>("/api/tags", signal),
  tagTargets: (id: string, signal?: AbortSignal) => get<TagTargets>(`/api/tags/${id}`, signal),
  createHierarchy: (name: string) => request<{ id: string }>("POST", "/api/tag-hierarchies", { name }),
  createTag: (hierarchy: string, parent: string | null, name: string) =>
    request<{ id: string }>("POST", "/api/tags", { hierarchy, parent, name }),
  renameTag: (id: string, name: string) => request<object>("PATCH", `/api/tags/${id}`, { name }),
  assign: (target_kind: "blob" | "lineage" | "revision", target: string, hierarchy: string, tag: string | null) =>
    request<object>("POST", "/api/assignments", { target_kind, target, hierarchy, tag }),
  lineages: (signal?: AbortSignal) => get<LineageSummary[]>("/api/lineages", signal),
  lineage: (id: string, signal?: AbortSignal) => get<LineageView>(`/api/lineages/${id}`, signal),
  createLineage: (
    title: string,
    revisions: { blob: string; label: string | null; parents: (number | string)[] }[],
    suggestion?: string,
    modifications?: unknown,
  ) =>
    request<{ id: string }>("POST", "/api/lineages", { title, revisions, suggestion, modifications, request_id: rid() }),
  renameLineage: (id: string, title: string) => request<object>("PATCH", `/api/lineages/${id}`, { title }),
  removeLineage: (id: string) => request<object>("DELETE", `/api/lineages/${id}`),
  addRevision: (lineage: string, blob: string, label: string | null, parents: string[], suggestion?: string) =>
    request<{ id: string }>("POST", `/api/lineages/${lineage}/revisions`, {
      blob,
      label,
      parents,
      suggestion,
      request_id: rid(),
    }),
  updateRevision: (id: string, patch: { label?: string | null; parents?: string[] }) =>
    request<object>("PATCH", `/api/revisions/${id}`, patch),
  removeRevision: (id: string) => request<object>("DELETE", `/api/revisions/${id}`),
  history: (signal?: AbortSignal) => get<OpView[]>("/api/history", signal),
  /** Every current file below directory `path`, and whether a statement could name it by path. */
  files: (path: string, signal?: AbortSignal) => get<FilesBelow>(`/api/files?${q({ path })}`, signal),
  /** Current statements, or all with `history`; with `manifest`, those that name it. */
  statements: (history: boolean, manifest?: string, signal?: AbortSignal) => get<Statement[]>(`/api/link-statements?${q({ history, manifest })}`, signal),
  statement: (id: string, signal?: AbortSignal) => exactly<StatementDetail>(`/api/link-statements/${encodeURIComponent(id)}`, signal),
  /**
   * Submit a link statement: the header, then one line per link, as JSON
   * Lines. The body is built from one part per line, never one long string.
   * A rejection is an ApiError whose `failures` lists the failing lines.
   */
  submitStatement: (header: object, lines: object[]) => {
    const parts = [`${JSON.stringify(header)}\n`];
    for (const l of lines) parts.push(`${JSON.stringify(l)}\n`);
    const body = new Blob(parts, { type: "application/jsonl" });
    return request<AcceptedStatement>(
      "POST",
      `/api/link-statements?${q({ request_id: rid() })}`,
      undefined,
      { body, type: "application/jsonl" },
    );
  },
  withdrawStatement: (id: string) => request<object>("POST", `/api/link-statements/${encodeURIComponent(id)}/withdraw`),
  /** Stop showing bundle `id` at `base`, whose latest check is scan `scan`. */
  dismissCheck: (id: string, base: string, scan: number) =>
    request<{ op: string | null }>("POST", `/api/link-statements/${encodeURIComponent(id)}/dismiss`, { base, scan, request_id: rid() }),
  undoDismissal: (id: string, base: string) =>
    request<{ op: string | null }>("POST", `/api/link-statements/${encodeURIComponent(id)}/undo-dismiss`, { base, request_id: rid() }),
  bundleCheck: (scan: number, signal?: AbortSignal) => get<BundleCheckDetail>(`/api/bundle-checks/${scan}`, signal),
  /** Verify files, each rendered as a manifest the way `manifest` says. */
  treatAsManifests: (paths: string[], manifest: ManifestRequest) => request<{ id: number; public_id: string }>("POST", "/api/scans", treatBody(paths, manifest)),
  converters: (signal?: AbortSignal) => get<Converter[]>("/api/converters", signal),
  converter: (name: string, version: string, signal?: AbortSignal) =>
    get<ConverterDetail>(`/api/converters/${encodeURIComponent(name)}/${encodeURIComponent(version)}`, signal),
  registerConverter: (name: string, version: string, script: string) =>
    request<{ name: string; version: string; op: string | null }>("POST", "/api/converters", { name, version, script, request_id: rid() }),
  /** Manifests, newest first, a page of them: those whose current path or rendering contains `text`, if given. */
  manifests: (text: string, offset: number, limit: number, signal?: AbortSignal) =>
    get<ManifestPage>(`/api/manifests?${q({ q: text || undefined, offset, limit })}`, signal),
  manifest: (id: string, signal?: AbortSignal) => get<Manifest>(`/api/manifests/${encodeURIComponent(id)}`, signal),
  records: (id: string, query: RecordQuery, signal?: AbortSignal) => exactly<RecordsPage>(`/api/manifests/${encodeURIComponent(id)}/records?${q({ ...query, data: query.data === false ? "false" : undefined })}`, signal),
  adoptRoot: () => request<{ epoch: string }>("POST", "/api/root/adopt"),
  setHorizon: (days: number) => request<object>("PUT", "/api/settings", { verify_horizon_days: days }),
};
