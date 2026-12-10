import type { BundleState, Converter, Entry, ReportOutcome, Status } from "./types";

export function fmtBytes(n: number | null | undefined): string {
  if (n == null) return "";
  if (n < 1024) return `${n} B`;
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let v = n / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${units[i]}`;
}

export function fmtTime(ms: number | null | undefined): string {
  if (ms == null) return "";
  return new Date(ms).toLocaleString();
}

export function ago(ms: number | null | undefined, now = Date.now()): string {
  if (ms == null) return "never";
  const s = Math.max(0, Math.round((now - ms) / 1000));
  if (s < 5) return "just now";
  if (s < 60) return `${s} s ago`;
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min ago`;
  const h = Math.round(m / 60);
  if (h < 48) return `${h} h ago`;
  const d = Math.round(h / 24);
  if (d < 60) return `${d} days ago`;
  const mo = Math.round(d / 30);
  if (mo < 24) return `${mo} months ago`;
  return `${Math.round(d / 365)} years ago`;
}

/** Display form of an API path (which is already lossless text). */
export function displayPath(path: string): string {
  return path === "" ? "/" : `/${path}`;
}

export function parentPath(path: string): string {
  const i = path.lastIndexOf("/");
  return i < 0 ? "" : path.slice(0, i);
}

export function baseName(path: string): string {
  const i = path.lastIndexOf("/");
  return i < 0 ? path : path.slice(i + 1);
}

export function shortId(id: string | null | undefined): string {
  if (!id) return "";
  const i = id.indexOf("_");
  return i < 0 ? id.slice(0, 10) : id.slice(0, i + 9);
}

export const STATUS_LABEL: Record<Status, string> = {
  verified: "verified",
  modified: "modified?",
  plausible: "plausible",
  changed: "changed",
  unidentified: "unidentified",
  listed: "listed",
  stale: "stale listing",
  unlisted: "not listed",
  boundary: "mount boundary",
  symlink: "symlink",
  other: "special file",
  unknown: "unknown",
  gone: "gone",
  previous_epoch: "previous epoch",
  formerly_verified: "formerly",
};

export const STATUS_HELP: Record<Status, string> = {
  verified: "A full read recognized this content at this location, and nothing seen since contradicts it.",
  modified: "Content was established earlier, but the file's size or timestamps have changed since. Check or Verify.",
  plausible: "A sample check agreed with the expected content. Changes outside the sampled blocks would be missed.",
  changed: "A comparison ruled out the expected content here. The current content is unidentified.",
  unidentified: "Never fully read at this location. Its content is unknown.",
  listed: "Listed completely; unchanged since as far as later observations show.",
  stale: "The directory changed since its last complete listing; current entries are not established.",
  unlisted: "Seen but never listed: its entries are unknown, not empty.",
  boundary: "On another filesystem; not entered.",
  symlink: "Symbolic link; recorded, never followed.",
  other: "Device, FIFO, or socket; recorded, never read.",
  unknown: "Name seen, but its metadata could not be read.",
  gone: "No longer present at this path in the current view (history).",
  previous_epoch: "Seen in an earlier identity epoch; not established in the current filesystem context.",
  formerly_verified: "This location was verified with this content earlier; its content has since changed or been ruled out.",
};

export const END_REASON: Record<string, string> = {
  absent_in_listing: "a complete listing of its directory omitted it",
  ancestor_ended: "a parent directory was replaced or removed",
  replaced: "a different object (new inode) now occupies this path",
  type_changed: "the entry type changed",
  continuity_unresolved: "continuity with later observations could not be established",
};

const MODIFIED_FIELD = { size: "size", mtime: "modification time", ctime: "change time (permissions, links, …)" };

const CHECK_RESULT: Record<string, string> = {
  sample_match: "a sample match",
  sample_mismatch: "a sample mismatch",
  size_mismatch: "a size mismatch",
  no_baseline: "not compared",
};

/**
 * Whether a `changed` file's latest check is the comparison that ruled its
 * Blob out. A size or sample mismatch with the Blob a changed file's
 * evidence is about refreshes that evidence (IMPLEMENTATION.md 1.9), so it
 * is exactly when the latest check is such a mismatch with that Blob. Any
 * other latest check came later: a comparison with another Blob, named by a
 * request or a bundle, or one with this Blob that was not made again.
 */
function checkRuledOut(e: Entry): boolean {
  return !!e.check && e.check.blob === e.blob && (e.check.result === "size_mismatch" || e.check.result === "sample_mismatch");
}

/** One-paragraph explanation of an entry's evidence, newest facts first. */
export function explain(e: Entry, now = Date.now()): string {
  const b = (id: string | null) => (id ? shortId(id) : "?");
  const parts: string[] = [];
  switch (e.status) {
    case "verified":
      parts.push(`Verified as ${b(e.blob)} by a full read ${ago(e.verified_at, now)}; metadata unchanged since.`);
      if (e.check && e.check.at > (e.verified_at ?? 0)) {
        if (!e.check.blob || e.check.blob === e.blob) parts.push(`Last sample check ${ago(e.check.at, now)}: ${e.check.result.replace("_", " ")}.`);
        else
          parts.push(
            `The latest check, ${ago(e.check.at, now)}, compared it with another Blob, ${b(e.check.blob)}, which a request or a bundle named: ${CHECK_RESULT[e.check.result] ?? e.check.result}. That is about ${b(e.check.blob)}, not about what this file holds.`,
          );
      }
      if (e.overdue) parts.push("The verification is older than the verification horizon (overdue, not absent).");
      break;
    case "modified":
      parts.push(
        `Content was ${e.verified_blob === e.blob && e.verified_at === e.content_at ? "verified" : "plausibly"} ${b(e.blob)} as of ${ago(e.content_at, now)}, but its ${MODIFIED_FIELD[e.modified ?? "mtime"]} has changed since. Metadata alone does not prove a content change: Check or Verify.`,
      );
      break;
    case "plausible":
      parts.push(`A sample check ${ago(e.content_at, now)} matched ${b(e.blob)}.`);
      parts.push(
        e.verified_at
          ? `Last full verification here: ${ago(e.verified_at, now)}.`
          : "Never fully verified at this location (the match is against content previously seen at this path).",
      );
      parts.push("Changes outside the sampled blocks would not be detected.");
      break;
    case "changed": {
      const c = e.check;
      const how = c && checkRuledOut(e) ? (c.result === "size_mismatch" ? "A size comparison" : "A sample comparison") : "A comparison";
      parts.push(`${how} ${ago(e.content_at, now)} ruled out ${b(e.blob)} at this location. The current content is unidentified until Verify.`);
      if (c && !checkRuledOut(e)) {
        if (!c.blob) parts.push(`The latest check, ${ago(c.at, now)}, had nothing to compare it with.`);
        else if (c.blob === e.blob)
          parts.push(`The latest check, ${ago(c.at, now)}, did not compare it again: ${b(e.blob)} is already ruled out here, and only a full read changes that.`);
        else
          parts.push(
            `The latest check, ${ago(c.at, now)}, compared it with another Blob, ${b(c.blob)}, which a request or a bundle named: ${CHECK_RESULT[c.result] ?? c.result}. A comparison never lifts what was ruled out; only a Verify says what the file holds.`,
          );
      }
      if (e.verified_blob) parts.push(`Earlier tags and revisions stay with ${b(e.verified_blob)}.`);
      break;
    }
    case "unidentified":
      parts.push("Never fully read at this location; content unknown.");
      if (e.prev_blob) parts.push(`Earlier, ${b(e.prev_blob)} was verified at this path; Check compares against it.`);
      if (e.check?.result === "no_baseline") parts.push(`Last Check (${ago(e.check.at, now)}) had nothing to compare against.`);
      break;
    case "listed":
      parts.push(
        `Listed completely ${ago(e.listing?.listed_at, now)} (scan #${e.listing?.scan_seq ?? "?"}, ${e.listing?.entries ?? 0} entries); no change observed since.`,
      );
      break;
    case "stale":
      parts.push(`Listed ${ago(e.listing?.listed_at, now)}, but the directory has changed since; current entries are not established.`);
      break;
    case "gone":
      parts.push(`Not present in the current view since ${ago(e.ended_at, now)}: ${END_REASON[e.end_reason ?? ""] ?? e.end_reason}.`);
      parts.push("This does not prove its content was deleted rather than moved.");
      break;
    default:
      parts.push(STATUS_HELP[e.status]);
  }
  if (e.issue) parts.push(`Last attempt ${ago(e.issue.at, now)} failed (${e.issue.code}${e.issue.detail ? `: ${e.issue.detail}` : ""}); the evidence above is last-known.`);
  if (e.listing?.issue) parts.push(`Last listing attempt failed: ${e.listing.issue.code}.`);
  if (e.meta_issue) parts.push(`Metadata unavailable: ${e.meta_issue}.`);
  return parts.join(" ");
}

/** Whether an entry's content is exactly known (taggable, usable as a revision). */
export function exact(e: Entry): boolean {
  return e.status === "verified" && !!e.blob;
}

export function naturalCompare(a: string, b: string): number {
  return a.localeCompare(b, undefined, { numeric: true, sensitivity: "base" });
}

export function plural(n: number, one: string, many = `${one}s`): string {
  return `${n} ${n === 1 ? one : many}`;
}

/** A setting this browser remembers (localStorage), false when unset or unavailable. */
export function loadFlag(key: string): boolean {
  try {
    return localStorage.getItem(key) === "1";
  } catch {
    return false;
  }
}

export function saveFlag(key: string, on: boolean) {
  try {
    localStorage.setItem(key, on ? "1" : "0");
  } catch {
    // Remembered for this page only.
  }
}

export const BUNDLE_STATE_LABEL: Record<BundleState, string> = {
  intact: "intact",
  plausibly_intact: "plausibly intact",
  damaged: "damaged",
  unresolved: "unresolved",
};

export const BUNDLE_STATE_HELP: Record<BundleState, string> = {
  intact: "Every expected path held the bundle's Blob, verified by a full read.",
  plausibly_intact: "Every expected path matched, some of them only by sample.",
  damaged: "At least one expected path was changed or missing.",
  unresolved: "Nothing was found changed or missing, but some paths could not be decided.",
};

export const OUTCOME_LABEL: Record<ReportOutcome, string> = {
  verified_match: "verified match",
  sample_match: "sample match",
  changed: "changed",
  missing: "missing",
  unresolved: "unresolved",
};

/** Why a path line of a statement does not resolve (DESIGN.md §12.2). */
export const FAILURE_REASON: Record<string, string> = {
  location_unknown: "no current regular file there",
  occurrence_unidentified: "never verified, or replaced since",
  modified_since_verification: "may have been modified since it was verified",
  content_contradicted: "a later comparison ruled out the verified content",
  evidence_unresolved: "a later read or observation failed",
  observation_too_old: "not observed recently enough",
  invalid: "not a valid line",
  unknown_blob: "names an unknown Blob",
};

/**
 * A JSON number whose text JavaScript would change, such as an integer
 * beyond 2^53 or `1.50`: kept as the server sent it, which is as stored.
 */
export class RawNumber {
  constructor(readonly text: string) {}
}

/**
 * The members of an object that `parseExact` made, in the order the text
 * gives them, duplicate keys included: as stored. The object's own
 * properties are JavaScript's view of it (integer-like keys first, the
 * last of duplicate keys), for code that needs a plain object.
 */
export const ENTRIES: unique symbol = Symbol("entries");

type Ordered = { [ENTRIES]?: [string, unknown][] };

/** The members of an object in the order the server gave them, duplicates included. */
export function entriesOf(value: object): [string, unknown][] {
  return (value as Ordered)[ENTRIES] ?? Object.entries(value);
}

const NUMBER = /-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/y;
/** A key that JavaScript orders before the others: an array index. */
const INDEX = /^(?:0|[1-9][0-9]{0,9})$/;

/**
 * Parse JSON as stored: each object also keeps its members in order, with
 * duplicate keys (`ENTRIES`), and each number whose text a JavaScript
 * number would change is a `RawNumber`. For views that show records or
 * the values links name; anything else reads the objects as usual.
 */
export function parseExact(text: string): unknown {
  let i = 0;
  const fail = (): never => {
    throw new SyntaxError(`not JSON at offset ${i}`);
  };
  const ws = () => {
    for (;;) {
      const c = text.charCodeAt(i);
      if (c === 32 || c === 10 || c === 13 || c === 9) i++;
      else return;
    }
  };
  const str = (): string => {
    if (text.charCodeAt(i) !== 34) fail();
    const start = i;
    let escaped = false;
    for (i++; ; i++) {
      const c = text.charCodeAt(i);
      if (c === 34) break;
      if (c === 92) {
        escaped = true;
        i++;
      } else if (Number.isNaN(c)) fail();
    }
    i++;
    return escaped ? (JSON.parse(text.slice(start, i)) as string) : text.slice(start + 1, i - 1);
  };
  const word = (w: string, v: unknown) => {
    if (!text.startsWith(w, i)) fail();
    i += w.length;
    return v;
  };
  const value = (): unknown => {
    ws();
    const c = text.charCodeAt(i);
    if (c === 123) {
      i++;
      const obj: Record<string, unknown> = {};
      // The members in order, kept only once JavaScript's view would
      // differ: a key it puts first (integer-like) or a duplicate key.
      let entries: [string, unknown][] | null = null;
      ws();
      if (text.charCodeAt(i) === 125) i++;
      else
        for (;;) {
          ws();
          const k = str();
          ws();
          if (text.charCodeAt(i++) !== 58) fail();
          const v = value();
          if (entries) entries.push([k, v]);
          else if (INDEX.test(k) || Object.hasOwn(obj, k)) {
            // So far the object's own order is the text's.
            entries = Object.entries(obj);
            entries.push([k, v]);
          }
          // A key `__proto__` is a member, as JSON.parse makes it.
          if (k === "__proto__") Object.defineProperty(obj, k, { value: v, enumerable: true, writable: true, configurable: true });
          else obj[k] = v;
          ws();
          const d = text.charCodeAt(i++);
          if (d === 125) break;
          if (d !== 44) fail();
        }
      if (entries) Object.defineProperty(obj, ENTRIES, { value: entries });
      return obj;
    }
    if (c === 91) {
      i++;
      const arr: unknown[] = [];
      ws();
      if (text.charCodeAt(i) === 93) i++;
      else
        for (;;) {
          arr.push(value());
          ws();
          const d = text.charCodeAt(i++);
          if (d === 93) break;
          if (d !== 44) fail();
        }
      return arr;
    }
    if (c === 34) return str();
    if (c === 116) return word("true", true);
    if (c === 102) return word("false", false);
    if (c === 110) return word("null", null);
    NUMBER.lastIndex = i;
    const m = NUMBER.exec(text);
    if (!m) return fail();
    i += m[0].length;
    const n = Number(m[0]);
    return String(n) === m[0] ? n : new RawNumber(m[0]);
  };
  const v = value();
  ws();
  if (i !== text.length) fail();
  return v;
}

/** JSON text of a value from `parseExact`, as stored: minified, or indented by `indent` spaces. */
export function jsonText(value: unknown, indent = 0): string {
  return jsonTextUpTo(value, indent, Infinity).text;
}

/**
 * The first `limit` characters of `jsonText(value, indent)`, and whether
 * there are more: what a view shows of a value, written only that far,
 * so that a record of many megabytes costs what its first line does.
 */
export function jsonTextUpTo(value: unknown, indent: number, limit: number): { text: string; cut: boolean } {
  const parts: string[] = [];
  let length = 0;
  const put = (t: string) => {
    parts.push(t);
    length += t.length;
  };
  const write = (v: unknown, depth: number) => {
    if (length > limit) return;
    if (v instanceof RawNumber) return put(v.text);
    if (typeof v === "string") return put(JSON.stringify(v.length > limit ? v.slice(0, limit) : v));
    if (v === null || typeof v !== "object") return put(JSON.stringify(v) ?? "null");
    const pad = indent ? `\n${" ".repeat(indent * (depth + 1))}` : "";
    const end = indent ? `\n${" ".repeat(indent * depth)}` : "";
    const sep = indent ? ": " : ":";
    let n = 0;
    // Each member, until the limit: an array of a million elements costs
    // what its first few do.
    const member = (k: string | null, x: unknown) => {
      put((n++ ? "," : "") + pad + (k === null ? "" : JSON.stringify(k) + sep));
      write(x, depth + 1);
      return length <= limit;
    };
    if (Array.isArray(v)) {
      put("[");
      for (const x of v) if (!member(null, x)) return;
      return put(n ? end + "]" : "]");
    }
    put("{");
    const ordered = (v as Ordered)[ENTRIES];
    if (ordered) {
      for (const [k, x] of ordered) if (!member(k, x)) return;
    } else {
      for (const k in v) if (!member(k, (v as Record<string, unknown>)[k])) return;
    }
    put(n ? end + "}" : "}");
  };
  write(value, 0);
  const text = parts.join("");
  return text.length > limit ? { text: text.slice(0, limit), cut: true } : { text, cut: false };
}

/** Converters by name, and of one name the newest version first. */
export function byNameNewestFirst(list: Converter[]): Converter[] {
  return [...list].sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : b.created_at - a.created_at));
}
