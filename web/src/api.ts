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

/** Send a request with the stored token. */
async function send(method: string, url: string, body?: unknown, raw?: RawBody): Promise<Response> {
  let headers: Headers;
  try {
    headers = authHeaders(token());
  } catch {
    // A stored token that cannot be sent in a header is no token at all.
    unauthorized();
    throw new ApiError(401, "the stored access token cannot be used");
  }
  const init: RequestInit = { method, headers };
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
  } catch {
    // One retry on a network failure. Mutations carry a request ID, so a
    // retry of a committed command returns the original result.
    res = await fetch(url, init);
  }
  if (res.status === 401) unauthorized();
  return res;
}

async function request<T>(method: string, url: string, body?: unknown, raw?: RawBody, exact = false): Promise<T> {
  const res = await send(method, url, body, raw);
  const text = await res.text();
  const data = text ? (exact && res.ok ? parseExact(text) : JSON.parse(text)) : null;
  if (!res.ok) throw new ApiError(res.status, data?.error ?? res.statusText, data);
  return data as T;
}

/**
 * GET a view that carries JSON values as stored, manifest records or the
 * values links name: numbers that JavaScript would change are kept as
 * `RawNumber`s (`parseExact`).
 */
function exactly<T>(url: string): Promise<T> {
  return request<T>("GET", url, undefined, undefined, true);
}

/** A file that the API serves as itself, such as an artifact. */
async function file(url: string): Promise<Blob> {
  const res = await send("GET", url);
  if (!res.ok) {
    const data = await res.json().catch(() => null);
    throw new ApiError(res.status, data?.error ?? res.statusText);
  }
  return res.blob();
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
  tree: (path: string) => request<TreeNode[]>("GET", `/api/tree?${q({ path })}`),
  dir: (path: string, history: boolean) => request<DirView>("GET", `/api/dir?${q({ path, history })}`),
  location: (path: string) => exactly<LocationDetail>(`/api/location?${q({ path })}`),
  search: (text: string) => request<Entry[]>("GET", `/api/search?${q({ q: text })}`),
  blobs: (filter: string, text: string) => request<BlobRow[]>("GET", `/api/blobs?${q({ filter, q: text || undefined })}`),
  blob: (id: string) => exactly<BlobDetail>(`/api/blobs/${id}`),
  /** An artifact of a Blob, such as its thumbnail, as named in a view. */
  artifact: (blob: string, name: string) => file(`/api/blobs/${encodeURIComponent(blob)}/artifacts/${encodeURIComponent(name)}`),
  /** Every file holding Blob `blob` shows the thumbnail of Blob `from`. */
  setThumbnailOverride: (blob: string, from: string) =>
    request<object>("PUT", `/api/blobs/${encodeURIComponent(blob)}/thumbnail-override`, { blob: from }),
  clearThumbnailOverride: (blob: string) => request<object>("DELETE", `/api/blobs/${encodeURIComponent(blob)}/thumbnail-override`),
  scans: () => request<ScanView[]>("GET", "/api/scans"),
  scan: (id: number) => request<ScanDetail>("GET", `/api/scans/${id}`),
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
  suggestions: () => request<Suggestion[]>("GET", "/api/suggestions"),
  /** Accept a scan suggestion (the scan it queued) or a link suggestion (the statements it submitted). */
  acceptSuggestion: (id: string) =>
    request<{ id: number; public_id: string } | { statements: AcceptedStatement[] }>("POST", `/api/suggestions/${id}/accept`, { request_id: rid() }),
  tags: () => request<Hierarchy[]>("GET", "/api/tags"),
  tagTargets: (id: string) => request<TagTargets>("GET", `/api/tags/${id}`),
  createHierarchy: (name: string) => request<{ id: string }>("POST", "/api/tag-hierarchies", { name }),
  createTag: (hierarchy: string, parent: string | null, name: string) =>
    request<{ id: string }>("POST", "/api/tags", { hierarchy, parent, name }),
  renameTag: (id: string, name: string) => request<object>("PATCH", `/api/tags/${id}`, { name }),
  assign: (target_kind: "blob" | "lineage" | "revision", target: string, hierarchy: string, tag: string | null) =>
    request<object>("POST", "/api/assignments", { target_kind, target, hierarchy, tag }),
  lineages: () => request<LineageSummary[]>("GET", "/api/lineages"),
  lineage: (id: string) => request<LineageView>("GET", `/api/lineages/${id}`),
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
  history: () => request<OpView[]>("GET", "/api/history"),
  /** Every current file below directory `path`, and whether a statement could name it by path. */
  files: (path: string) => request<FilesBelow>("GET", `/api/files?${q({ path })}`),
  /** Current statements, or all with `history`; with `manifest`, those that name it. */
  statements: (history: boolean, manifest?: string) => request<Statement[]>("GET", `/api/link-statements?${q({ history, manifest })}`),
  statement: (id: string) => exactly<StatementDetail>(`/api/link-statements/${encodeURIComponent(id)}`),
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
  bundleCheck: (scan: number) => request<BundleCheckDetail>("GET", `/api/bundle-checks/${scan}`),
  /** Verify files, each rendered as a manifest the way `manifest` says. */
  treatAsManifests: (paths: string[], manifest: ManifestRequest) => request<{ id: number; public_id: string }>("POST", "/api/scans", treatBody(paths, manifest)),
  converters: () => request<Converter[]>("GET", "/api/converters"),
  converter: (name: string, version: string) =>
    request<ConverterDetail>("GET", `/api/converters/${encodeURIComponent(name)}/${encodeURIComponent(version)}`),
  registerConverter: (name: string, version: string, script: string) =>
    request<{ name: string; version: string; op: string | null }>("POST", "/api/converters", { name, version, script, request_id: rid() }),
  /** Manifests, newest first, a page of them: those whose current path or rendering contains `text`, if given. */
  manifests: (text: string, offset: number, limit: number) =>
    request<ManifestPage>("GET", `/api/manifests?${q({ q: text || undefined, offset, limit })}`),
  manifest: (id: string) => request<Manifest>("GET", `/api/manifests/${encodeURIComponent(id)}`),
  records: (id: string, query: RecordQuery) => exactly<RecordsPage>(`/api/manifests/${encodeURIComponent(id)}/records?${q({ ...query })}`),
  adoptRoot: () => request<{ epoch: string }>("POST", "/api/root/adopt"),
  setHorizon: (days: number) => request<object>("PUT", "/api/settings", { verify_horizon_days: days }),
};
