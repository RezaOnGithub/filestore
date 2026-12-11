// Dialogs for manifests (DESIGN.md §12.1, §12.2, §12.4): treating files as
// manifests, registering a converter, linking files to a manifest's
// records, and linking one file to a record by hand.

import { useEffect, useMemo, useState } from "react";
import type { ReactNode } from "react";
import { ApiError, BODY_LIMIT, api, bodySize, treatBody } from "./api";
import { BundlesHere, DirPicker, IncompleteDirs, RejectedLines, UnresolvedFiles, incompleteOf, submitter, useBundlesAt } from "./bundleDialogs";
import { PathPicker } from "./dialogs";
import { useApi, useApp, useScan } from "./state";
import type { Entry, FilesBelow, Manifest, ManifestRequest, RecordView, RecordsPage, StatementFailure } from "./types";
import { baseName, byNameNewestFirst, displayPath, fmtBytes, jsonText, parentPath, plural, shortId } from "./util";
import { ErrorBox, Loading, Modal, PathLink, usePending } from "./widgets";

// ----- treat as manifest ------------------------------------------------------

/** The configuration typed for a converter: a JSON object, or why not. */
function parseConfig(text: string): { config?: Record<string, unknown>; error?: string } {
  if (!text.trim()) return { config: {} };
  try {
    const v: unknown = JSON.parse(text);
    if (v === null || typeof v !== "object" || Array.isArray(v)) return { error: "The configuration must be a JSON object, such as {} or {\"key\": \"value\"}." };
    return { config: v as Record<string, unknown> };
  } catch (e) {
    return { error: `The configuration is not JSON: ${(e as Error).message}` };
  }
}

/**
 * Treat files as manifests: a Verify of each that asks for it to be
 * rendered by `json`, `jsonl`, or a registered converter with its
 * configuration. The scan's view then shows what it made and why a
 * rendering failed.
 */
export function TreatAsManifestDialog({ paths, onClose }: { paths: string[]; onClose(): void }) {
  const { toast, go, pollNow } = useApp();
  const { busyScan } = useScan();
  const converters = useApi((signal) => api.converters(signal), []);
  const [choice, setChoice] = useState("builtin:json");
  const [configText, setConfigText] = useState("{}");
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  const isConverter = choice.startsWith("converter:");
  const parsed = useMemo(() => (isConverter ? parseConfig(configText) : { config: {} }), [isConverter, configText]);
  const what = paths.length === 1 ? displayPath(paths[0]) : plural(paths.length, "file");
  const req: ManifestRequest = useMemo(() => {
    if (!isConverter) return { extractor: choice.slice("builtin:".length) as "json" | "jsonl" };
    const key = choice.slice("converter:".length);
    const i = key.indexOf("/");
    return { converter: key.slice(0, i), version: key.slice(i + 1), config: parsed.config };
  }, [choice, isConverter, parsed.config]);
  // One request must fit the server's limit: a selection of thousands of
  // long names may not. Refused here rather than split.
  const size = useMemo(() => bodySize(treatBody(paths, req)), [paths, req]);
  const fits = Math.max(1, Math.floor((paths.length * BODY_LIMIT * 0.95) / size));
  const tooLarge = size > BODY_LIMIT;
  const submit = async () => {
    if (parsed.error || tooLarge) return;
    setPending(true);
    setError(null);
    try {
      const r = await api.treatAsManifests(paths, req);
      const waits = busyScan != null ? ` (it waits for scan #${busyScan})` : "";
      toast(`Scan #${r.id} queued: a Verify of ${what} that renders ${paths.length === 1 ? "it" : "each"} as a manifest${waits}`);
      pollNow();
      onClose();
      go({ tab: "scans", scan: r.id });
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setPending(false);
    }
  };
  return (
    <Modal title={`Treat ${what} as ${paths.length === 1 ? "a manifest" : "manifests"}`} onClose={onClose} wide>
      <p className="muted small">
        A manifest is a file whose content is rendered as JSON records, kept in the catalog: {paths.length === 1 ? "the file" : "each file"} stays where it is, unchanged. This requests a
        Verify that reads {paths.length === 1 ? "it" : "each"} in full and renders it; the request is the record of your decision, also if rendering fails. The scan's view shows the
        manifests it made, and why a rendering failed.
      </p>
      {paths.length > 1 && (
        <div className="scroll-box small">
          {paths.slice(0, 50).map((p) => (
            <div key={p}>{displayPath(p)}</div>
          ))}
          {paths.length > 50 && <div className="muted">… and {paths.length - 50} more</div>}
        </div>
      )}
      <div className="two-col">
        <div>
          <b>Rendered by</b>
          <label className="radio">
            <input type="radio" checked={choice === "builtin:json"} onChange={() => setChoice("builtin:json")} /> <span className="mono">json</span>: the file is one JSON document, one
            record
          </label>
          <label className="radio">
            <input type="radio" checked={choice === "builtin:jsonl"} onChange={() => setChoice("builtin:jsonl")} /> <span className="mono">jsonl</span>: JSON Lines, one record per line
          </label>
          {converters.data &&
            byNameNewestFirst(converters.data).map((c) => {
              const key = `converter:${c.name}/${c.version}`;
              return (
                <label key={key} className="radio">
                  <input type="radio" checked={choice === key} onChange={() => setChoice(key)} /> ⚙ <span className="mono">{c.name}</span> version{" "}
                  <span className="mono">{c.version}</span> <span className="muted small">a converter, {plural(c.manifests, "manifest")} so far</span>
                </label>
              );
            })}
          {converters.data?.length === 0 && <p className="muted small">No converters are registered: a file in another format needs one (Manifests tab, Converters).</p>}
          <ErrorBox error={converters.error} />
        </div>
        <div>
          <b>Configuration</b>
          {isConverter ? (
            <>
              <p className="muted small">A JSON object, the converter's only argument; part of the manifest's identity.</p>
              <textarea className="mono wide" rows={4} value={configText} onChange={(e) => setConfigText(e.target.value)} spellCheck={false} />
              {parsed.error && <div className="field-error">{parsed.error}</div>}
            </>
          ) : (
            <p className="muted small">The built-in extractors take none.</p>
          )}
        </div>
      </div>
      {tooLarge && (
        <div className="error-box">
          These {paths.length.toLocaleString()} files make a request of {fmtBytes(size)}, and the server takes {fmtBytes(BODY_LIMIT)} in one: about {fits.toLocaleString()} files with names
          this long. Select fewer, and treat the rest in another request.
        </div>
      )}
      <ErrorBox error={error} />
      <div className="modal-foot">
        <button onClick={onClose}>Cancel</button>
        <button className="primary" disabled={pending || !!parsed.error || tooLarge} onClick={submit}>
          Verify and render
        </button>
      </div>
    </Modal>
  );
}

// ----- register a converter ---------------------------------------------------

/** A converter's name or version, as the server takes it. */
const LABEL = /^[a-z0-9][a-z0-9._-]{0,63}$/;

/** Register a converter: a name, a version, and the script, pasted or read from a file. */
export function RegisterConverterDialog({ onClose }: { onClose(): void }) {
  const { toast, pollNow, go } = useApp();
  const [name, setName] = useState("");
  const [version, setVersion] = useState("1");
  const [script, setScript] = useState("");
  const [error, setError] = useState<{ text: string; conflict: boolean } | null>(null);
  const [pending, setPending] = useState(false);
  const bad = [name, version].some((x) => !LABEL.test(x));
  const read = async (f: File | undefined) => {
    if (!f) return;
    setScript(await f.text());
    if (!name) setName(baseName(f.name).replace(/\.py$/, "").toLowerCase().replace(/[^a-z0-9._-]/g, "-").replace(/^[^a-z0-9]+/, ""));
  };
  const register = async () => {
    setPending(true);
    setError(null);
    try {
      const r = await api.registerConverter(name, version, script);
      toast(r.op ? `Registered converter ${name} version ${version}` : `Converter ${name} version ${version} is registered with this script already: nothing changed`);
      pollNow();
      onClose();
      go({ tab: "manifests", converter: `${name}/${version}` });
    } catch (e) {
      // A 409 is a name and version registered with another script only
      // if that converter exists; the server may also refuse with 409
      // because it is stopping.
      let conflict = false;
      if (e instanceof ApiError && e.status === 409 && !e.stopping) conflict = await api.converter(name, version).then(
        () => true,
        () => false,
      );
      setError({ text: (e as Error).message, conflict });
    } finally {
      setPending(false);
    }
  };
  return (
    <Modal title="Register a converter" onClose={onClose} wide>
      <p className="muted small">
        A converter is a Python script with PEP 723 inline metadata. It receives the file on descriptor 3 (<span className="mono">/dev/fd/3</span>), never its path, and its
        configuration as its only argument, and prints one JSON record per line. Registering stores the text and runs nothing; the text never changes, so a changed script is a new
        version. Pin its Python and dependency versions in the metadata, so that it renders the same records everywhere.
      </p>
      <div className="inline-form">
        <span>Name</span>
        <input className="mono" value={name} onChange={(e) => setName(e.target.value)} placeholder="ia-files" />
        <span>Version</span>
        <input className="mono" value={version} onChange={(e) => setVersion(e.target.value)} placeholder="1" />
      </div>
      {bad && (name || version) && <div className="field-error">A name and a version are 1 to 64 lowercase letters, digits, ., _, and -, starting with a letter or digit.</div>}
      <div className="inline-form">
        <span>Script</span>
        <input type="file" accept=".py,text/x-python,text/plain" onChange={(e) => read(e.target.files?.[0])} />
        <span className="muted small">or paste it below</span>
      </div>
      <textarea className="mono wide source-input" rows={16} value={script} onChange={(e) => setScript(e.target.value)} spellCheck={false} placeholder="# /// script&#10;# requires-python = …" />
      {error && (
        <div className="error-box">
          {error.text}
          {error.conflict && <p>Choose a new version: a registered script never changes, so other text under this name and version is refused.</p>}
        </div>
      )}
      <div className="modal-foot">
        <button onClick={onClose}>Cancel</button>
        <button className="primary" disabled={pending || bad || !script.trim()} onClick={register}>
          Register
        </button>
      </div>
    </Modal>
  );
}

// ----- link files to records ----------------------------------------------------

/** A key of a record as a JSON path step: `$.name`, or quoted when it needs it. */
function keyPath(key: string): string {
  return /^[A-Za-z_][A-Za-z0-9_]*$/.test(key) ? `$.${key}` : `$."${key}"`;
}

/** The keys whose values are strings in these records, in order of first appearance. */
function stringKeys(records: RecordView[]): string[] {
  const keys: string[] = [];
  for (const r of records) {
    if (r.data === null || typeof r.data !== "object" || Array.isArray(r.data)) continue;
    for (const [k, v] of Object.entries(r.data as Record<string, unknown>)) if (typeof v === "string" && !k.includes('"') && !keys.includes(k)) keys.push(k);
  }
  return keys;
}

/**
 * Why a record's value is not a safe relative path to take as a file's,
 * or null when it is one: never guessed at, so `./a` or `a//b` is not
 * `a` or `a/b`.
 */
function unsafePath(v: string): string | null {
  if (v === "") return "an empty string";
  if (v.includes("\0")) return "it holds a NUL character";
  if (/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/.test(v)) return "it is not valid Unicode";
  if (v.startsWith("/")) return "an absolute path";
  if (v.split("/").some((c) => c === "" || c === "." || c === "..")) return "it has an empty, `.`, or `..` component";
  return null;
}

/** The element at `path` of every record of manifest `id`, a page of 1,000 at a time. */
function useValues(id: string, path: string) {
  const [state, setState] = useState<{ path: string; values: RecordsPage["values"]; total: number | null; error: string | null; done: boolean }>({
    path,
    values: [],
    total: null,
    error: null,
    done: false,
  });
  useEffect(() => {
    // Another path, or the dialog closed: the request in flight is
    // aborted, so that it holds no connection behind a scan.
    const ctl = new AbortController();
    const cancelled = () => ctl.signal.aborted;
    setState({ path, values: [], total: null, error: null, done: false });
    if (!path) return;
    (async () => {
      const values: RecordsPage["values"] = [];
      try {
        for (;;) {
          const p = await api.records(id, { select: path, limit: 1000, offset: values.length }, ctl.signal);
          if (cancelled()) return;
          values.push(...p.values);
          const done = p.values.length === 0 || values.length >= p.total;
          setState({ path, values: [...values], total: p.total, error: null, done });
          if (done) return;
        }
      } catch (e) {
        if (!cancelled()) setState({ path, values: [], total: null, error: (e as Error).message, done: false });
      }
    })();
    return () => ctl.abort();
  }, [id, path]);
  // Until the effect has started for a new path, the state is the old
  // path's: never return values read at another path.
  return state.path === path ? state : { path, values: [], total: null, error: null, done: false };
}

/** Items of a list shown at most. */
const SHOWN = 50;

function Few<T>({ items, show }: { items: T[]; show(t: T): string }) {
  if (items.length === 0) return null;
  return (
    <div className="scroll-box small">
      {items.slice(0, SHOWN).map((t, i) => (
        <div key={i}>{show(t)}</div>
      ))}
      {items.length > SHOWN && <div className="muted">… and {items.length - SHOWN} more</div>}
    </div>
  );
}

/**
 * Link the files that a manifest's records name to those records
 * (DESIGN.md §12.4's last step, in general): each record gives, at a JSON
 * path, a file's path relative to a base directory. A preview says which
 * records match a file that would resolve, which match one that would
 * not, which name no file there, and which files no record names. Without
 * the bundle box, a statement links the matched files to their records;
 * with it, it is a bundle of every file below the base, which may replace
 * one bundle declared there without a manifest.
 */
export function LinkFilesDialog({ m, sample, onClose }: { m: Manifest; sample: RecordView[]; onClose(): void }) {
  const { runScan, toast, pollNow, go } = useApp();
  // Each record names a file, or the manifest as a whole describes every
  // file below the base (DESIGN.md §12.4's item metadata).
  const [mode, setMode] = useState<"records" | "whole">("records");
  const byRecord = mode === "records";
  const [base, setBase] = useState<string | null>(m.paths.length ? parentPath(m.paths[0]) : null);
  const [picking, setPicking] = useState(base == null);
  // The key choices come from the records the view shows, or else the
  // first 20.
  const first = useApi((signal) => (sample.length ? Promise.resolve(null) : api.records(m.id, { limit: 20 }, signal)), [m.id, sample.length > 0], false);
  const keys = useMemo(() => stringKeys(sample.length ? sample : (first.data?.records ?? [])), [sample, first.data]);
  const [typed, setTyped] = useState("");
  const [path, setPath] = useState("");
  // The first records' string-valued keys are the choices; `name` first.
  useEffect(() => {
    if (path || keys.length === 0) return;
    const k = keyPath(keys.includes("name") ? "name" : keys[0]);
    setTyped(k);
    setPath(k);
  }, [keys, path]);
  const values = useValues(m.id, path);
  const files = useApi((signal) => (base == null ? Promise.resolve(null) : api.files(base, signal)), [base]);
  const bundles = useBundlesAt(base ?? "");
  const [bundle, setBundle] = useState(false);
  const [replace, setReplace] = useState(true);
  // A rejection holds while the preview is the one it was made from;
  // once the file list is fetched again (after a scan), the preview says
  // what is right, and Link is enabled again if all resolves.
  const [rejection, setRejected] = useState<{ failures: StatementFailure[]; total: number; of: FilesBelow } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  const d = files.data ?? undefined;
  const rejected = rejection && rejection.of === d ? rejection : null;

  // Each record, matched to a file below the base by the value at `path`.
  const match = useMemo(() => {
    const byPath = new Map((d?.files ?? []).map((f) => [f.path, f]));
    const resolving: { ordinal: number; path: string }[] = [];
    const unresolvable: { ordinal: number; path: string; reason: string; message: string }[] = [];
    const absent: { ordinal: number; path: string }[] = [];
    const unmatched: { ordinal: number; why: string }[] = [];
    for (const v of values.values) {
      if (!v.found) unmatched.push({ ordinal: v.ordinal, why: `nothing at ${path}` });
      else if (typeof v.value !== "string") unmatched.push({ ordinal: v.ordinal, why: `not a string: ${jsonText(v.value).slice(0, 80)}` });
      else {
        const why = unsafePath(v.value);
        // The API's text form of a path writes `%` as `%25`.
        const text = v.value.replaceAll("%", "%25");
        const f = byPath.get(text);
        if (why) unmatched.push({ ordinal: v.ordinal, why: `${why}: ${JSON.stringify(v.value).slice(0, 80)}` });
        else if (!f) absent.push({ ordinal: v.ordinal, path: text });
        else if (f.reason) unresolvable.push({ ordinal: v.ordinal, path: text, reason: f.reason, message: f.message ?? "" });
        else resolving.push({ ordinal: v.ordinal, path: text });
      }
    }
    const named = new Map<string, number[]>();
    for (const r of [...resolving, ...unresolvable]) named.set(r.path, [...(named.get(r.path) ?? []), r.ordinal]);
    const unnamed = (d?.files ?? []).filter((f) => !named.has(f.path));
    const several = [...named].filter(([, o]) => o.length > 1);
    return { resolving, unresolvable, absent, unmatched, named, unnamed, several };
  }, [values.values, d, path]);

  // As a whole: every file below the base but those that hold the
  // manifest itself, which describes them, not itself.
  const whole = useMemo(() => {
    const own = new Set(m.paths);
    const at = (p: string) => (base ? `${base}/${p}` : p);
    const files = d?.files ?? [];
    const itself = files.filter((f) => own.has(at(f.path)));
    const others = files.filter((f) => !own.has(at(f.path)));
    return { itself, resolving: others.filter((f) => !f.reason), unresolvable: others.filter((f) => f.reason) };
  }, [d, base, m.paths]);

  const here = bundles.here;
  const replaceable = (s: { manifest: string | null }) => !s.manifest;
  const replaces = bundle && here.length === 1 && replaceable(here[0]) && replace ? here[0].id : undefined;
  const { unlisted, listable } = incompleteOf(d);
  const ready = (!byRecord || values.done) && !!d;
  const mustVerify = ready && (bundle ? d.unresolved > 0 : byRecord ? match.unresolvable.length > 0 : whole.unresolvable.length > 0);
  const blocked =
    !ready ||
    base == null ||
    d.truncated ||
    mustVerify ||
    (bundle ? d.total === 0 || !bundles.loaded : (byRecord ? match.resolving.length : whole.resolving.length) === 0);
  const configuration =
    (byRecord
      ? `link files to the records of a manifest: the value at ${path} of each record is a file's path relative to base`
      : "link every current file below base, but the manifest's own, to the manifest as a whole") +
    (bundle ? "; and declare every current file below base a bundle" : "");

  const verify = async () => {
    if (base == null) return;
    setRejected(null);
    setError(null);
    await runScan("verify", [{ path: base, kind: "dir", depth: null }]);
  };
  const submit = async () => {
    if (blocked || base == null || !d) return;
    setPending(true);
    setError(null);
    try {
      const header = { filestore_links: 1, manifest: m.id, submitter: submitter(configuration), base, ...(bundle ? { bundle: true } : {}), ...(replaces ? { replaces } : {}) };
      const lines = bundle
        ? d.files.map((f) => {
            const records = byRecord ? match.named.get(f.path) : undefined;
            return records ? { path: f.path, record: records[0] } : { path: f.path };
          })
        : byRecord
          ? [...match.resolving].sort((a, b) => a.ordinal - b.ordinal).map((r) => ({ path: r.path, record: r.ordinal }))
          : whole.resolving.map((f) => ({ path: f.path }));
      const r = await api.submitStatement(header, lines);
      toast(
        `${bundle ? "Declared bundle" : "Recorded statement"} ${shortId(r.id)}: ${plural(r.links, "link")} to ${shortId(m.id)}${r.replaces ? `, replacing ${shortId(r.replaces)}` : ""}`,
      );
      pollNow();
      onClose();
      if (bundle) go({ tab: "bundles", bundle: r.id });
      else go({ tab: "manifests", manifest: m.id, statement: r.id, record: null, converter: null });
    } catch (e) {
      const f = e instanceof ApiError ? e.failures : null;
      if (f) setRejected({ ...f, of: d });
      else setError((e as Error).message);
    } finally {
      setPending(false);
    }
  };

  return (
    <Modal title={`Link files to ${shortId(m.id)}`} onClose={onClose} wide>
      <div className="inline-form">
        <label className="radio inline">
          <input
            type="radio"
            checked={byRecord}
            onChange={() => {
              setMode("records");
              setRejected(null);
            }}
          />{" "}
          each record names a file
        </label>
        <label className="radio inline">
          <input
            type="radio"
            checked={!byRecord}
            onChange={() => {
              setMode("whole");
              setRejected(null);
            }}
          />{" "}
          the manifest as a whole describes the files below the base
        </label>
      </div>
      <p className="muted small">
        {byRecord
          ? "Each record names a file by a path relative to a base directory. This links each file a record names to that record, in one link statement that names this manifest; the file's views then show the record."
          : `This links every file below a base directory to the manifest as a whole, with no record, in one link statement that names it: for a manifest about all of them, such as an item's metadata. The manifest's own file is left out.`}{" "}
        It changes no file, can be withdrawn, and stays in history.
      </p>
      <div className="inline-form">
        <span>Base directory</span> <span className="mono">{base == null ? "choose a directory" : displayPath(base)}</span>
        <button className="link" onClick={() => setPicking(!picking)}>
          {picking ? "done" : "change…"}
        </button>
      </div>
      {picking && (
        <DirPicker
          picked={base}
          onPick={(p) => {
            setBase(p);
            setRejected(null);
          }}
        />
      )}
      {byRecord && (
      <form
        className="inline-form"
        onSubmit={(e) => {
          e.preventDefault();
          setPath(typed.trim());
          setRejected(null);
        }}
      >
        <span>Each record names its file at</span>
        <input className="mono" value={typed} onChange={(e) => setTyped(e.target.value)} placeholder="$.name" />
        <button type="submit">Use</button>
        {keys.map((k) => (
          <button
            key={k}
            type="button"
            className={path === keyPath(k) ? "chip on" : "chip"}
            onClick={() => {
              setTyped(keyPath(k));
              setPath(keyPath(k));
              setRejected(null);
            }}
            title={`The value of "${k}" in each record`}
          >
            {keyPath(k)}
          </button>
        ))}
        {values.error && <span className="field-error">{values.error}</span>}
      </form>
      )}
      {first.error && <ErrorBox error={first.error} />}
      <ErrorBox error={files.error ?? error} />
      {base == null ? (
        <p className="note">Choose the {byRecord ? "directory the records' paths are relative to" : "directory whose files the manifest describes"}.</p>
      ) : byRecord && !path ? (
        <p className="note">Give the JSON path at which each record names its file.</p>
      ) : !ready ? (
        byRecord && values.error ? null : (
          <Loading
            what={byRecord && !values.done && values.total != null ? `the records (${values.values.length.toLocaleString()} of ${values.total.toLocaleString()})` : `the files below ${displayPath(base)}`}
          />
        )
      ) : !byRecord ? (
        <>
          <table className="mini preview">
            <tbody>
              <tr>
                <td className="num">{whole.resolving.length}</td>
                <td>{whole.resolving.length === 1 ? "file resolves" : "files resolve"}: linked to the manifest as a whole</td>
              </tr>
              <tr className={whole.unresolvable.length ? "warn" : ""}>
                <td className="num">{whole.unresolvable.length}</td>
                <td>{whole.unresolvable.length === 1 ? "file would" : "files would"} not resolve: Verify first</td>
              </tr>
              <tr>
                <td className="num">{whole.itself.length}</td>
                <td>
                  {whole.itself.length === 1 ? "file holds" : "files hold"} the manifest itself: {bundle ? "on a line of the bundle, for its layout" : "left out"}
                </td>
              </tr>
            </tbody>
          </table>
          {whole.unresolvable.length > 0 && <UnresolvedFiles files={whole.unresolvable} />}
          {d.truncated && <p className="note">There are more files below the base than the UI can list ({d.files.length.toLocaleString()} listed). Use <span className="mono">filestore link</span>.</p>}
          <IncompleteDirs d={d} effect="they will not be linked." />
          <BundleBox d={d} bundle={bundle} setBundle={(on) => (setBundle(on), setRejected(null))} text={`every current file below ${displayPath(base)}, on lines without a record`}>
            <BundlesHere here={here} canReplace={replaceable} replace={replace} setReplace={setReplace} />
            {!bundles.loaded && !bundles.error && <p className="muted small">Looking up the bundles declared here…</p>}
            <ErrorBox error={bundles.error && `Cannot tell whether a bundle is declared here already: ${bundles.error}`} />
          </BundleBox>
        </>
      ) : (
        <>
          <table className="mini preview">
            <tbody>
              <tr>
                <td className="num">{match.resolving.length}</td>
                <td>{match.resolving.length === 1 ? "record names a file that resolves" : "records name a file that resolves"}: they are linked</td>
              </tr>
              <tr className={match.unresolvable.length ? "warn" : ""}>
                <td className="num">{match.unresolvable.length}</td>
                <td>{match.unresolvable.length === 1 ? "names a file that would not resolve" : "name a file that would not resolve"}: Verify it first</td>
              </tr>
              <tr>
                <td className="num">{match.absent.length}</td>
                <td>{match.absent.length === 1 ? "names no file present" : "name no file present"} below {displayPath(base)}</td>
              </tr>
              <tr>
                <td className="num">{match.unmatched.length}</td>
                <td>{match.unmatched.length === 1 ? "has" : "have"} no safe relative path at {path}: not matched</td>
              </tr>
              <tr>
                <td className="num">{match.unnamed.length}</td>
                <td>{match.unnamed.length === 1 ? "file" : "files"} below the base no record names</td>
              </tr>
            </tbody>
          </table>
          {match.unresolvable.length > 0 && (
            <>
              <p className="small">Files the records name that a statement could not name by path now:</p>
              <UnresolvedFiles files={match.unresolvable.map((u) => ({ path: u.path, reason: u.reason, message: u.message }))} />
            </>
          )}
          {match.absent.length > 0 && (
            <details>
              <summary className="small">Records that name no file present</summary>
              <Few items={match.absent} show={(a) => `record ${a.ordinal}: ${a.path}`} />
            </details>
          )}
          {match.unmatched.length > 0 && (
            <details>
              <summary className="small">Records not matched</summary>
              <Few items={match.unmatched} show={(u) => `record ${u.ordinal}: ${u.why}`} />
            </details>
          )}
          {match.unnamed.length > 0 && (
            <details>
              <summary className="small">Files no record names</summary>
              <Few items={match.unnamed} show={(f) => f.path} />
            </details>
          )}
          {match.several.length > 0 && (
            <p className="note small">
              {plural(match.several.length, "file is", "files are")} named by more than one record ({match.several.slice(0, 5).map(([p, o]) => `${p}: records ${o.join(", ")}`).join("; ")}).{" "}
              {bundle
                ? "A bundle has one line per file, so each is linked to its first record only; without the bundle, every record is linked."
                : "Each record is linked."}
            </p>
          )}
          {d.truncated && <p className="note">There are more files below the base than the UI can list ({d.files.length.toLocaleString()} listed). Use <span className="mono">filestore link</span>.</p>}
          <IncompleteDirs d={d} effect={bundle ? "they will not be part of the bundle, and records that name them match nothing." : "records that name them match nothing."} />
          <BundleBox d={d} bundle={bundle} setBundle={(on) => (setBundle(on), setRejected(null))} text={`every current file below ${displayPath(base)}, with the records on the lines that matched`}>
            <BundlesHere here={here} canReplace={replaceable} replace={replace} setReplace={setReplace} />
            {!bundles.loaded && !bundles.error && <p className="muted small">Looking up the bundles declared here…</p>}
            <ErrorBox error={bundles.error && `Cannot tell whether a bundle is declared here already: ${bundles.error}`} />
          </BundleBox>
        </>
      )}
      {rejected && <RejectedLines rejected={rejected} remedy="the evidence changed since this preview was made." />}
      {mustVerify && (
        <p className="note">
          Verify {displayPath(base ?? "")} to read every file below it in full and list every directory, then link again. Nothing is linked until every file the statement names resolves.
        </p>
      )}
      <div className="modal-foot">
        <button onClick={onClose}>Cancel</button>
        {base != null && (mustVerify || !!rejected || listable.length > 0) && (
          <button className={mustVerify ? "primary" : ""} onClick={verify} title="Full read of every file below, and a listing of every directory">
            Verify {displayPath(base)}
          </button>
        )}
        <button className={mustVerify ? "" : "primary"} disabled={blocked || pending || !!rejected} onClick={submit}>
          {bundle
            ? unlisted.length > 0
              ? "Declare the bundle without them"
              : "Link and declare the bundle"
            : byRecord
              ? linkLabel(match.resolving.length, new Set(match.resolving.map((r) => r.path)).size)
              : `Link ${plural(whole.resolving.length, "file")} to the manifest as a whole`}
        </button>
      </div>
    </Modal>
  );
}

/** What Link does, counted: records, and the files they name when fewer. */
function linkLabel(records: number, files: number): string {
  return records === files ? `Link ${plural(files, "file")}` : `Link ${plural(records, "record")} to ${plural(files, "file")}`;
}

/**
 * The box that makes the statement a bundle of every file below the base,
 * and what goes with it: the files that would not resolve, and `children`
 * (the bundles declared there, which one may be replaced).
 */
function BundleBox({ d, bundle, setBundle, text, children }: { d: FilesBelow; bundle: boolean; setBundle(on: boolean): void; text: string; children: ReactNode }) {
  return (
    <>
      <label className="block">
        <input type="checkbox" checked={bundle} onChange={(e) => setBundle(e.target.checked)} /> Declare the layout as a bundle too: {text}
      </label>
      {bundle && (
        <>
          {d.unresolved > 0 && (
            <>
              <p className="small warn">A bundle names every file below the base, and {plural(d.unresolved, "file")} would not resolve:</p>
              <UnresolvedFiles files={d.files} />
            </>
          )}
          {children}
        </>
      )}
    </>
  );
}

/**
 * Link one file, picked by path, to record `record`, optionally to an
 * entry in it, or with `record` null to the manifest as a whole; with a
 * role if given.
 */
export function LinkRecordDialog({ m, record, onClose }: { m: Manifest; record: number | null; onClose(): void }) {
  const { toast, pollNow } = useApp();
  const [pick, setPick] = useState<Entry | null>(null);
  const [entry, setEntry] = useState("");
  const [role, setRole] = useState("");
  const [rejected, setRejected] = useState<{ failures: StatementFailure[]; total: number } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const what = record != null ? `record ${record}` : "the manifest as a whole";
  const { pending, run } = usePending();
  const submit = async () => {
    if (!pick) return;
    setError(null);
    setRejected(null);
    try {
      const line = {
        path: pick.path,
        ...(record != null ? { record } : {}),
        ...(record != null && entry.trim() ? { entry: entry.trim() } : {}),
        ...(role.trim() ? { role: role.trim() } : {}),
      };
      const how = record != null ? "link one file to a record, by hand" : "link one file to the manifest as a whole, by hand";
      const r = await api.submitStatement({ filestore_links: 1, manifest: m.id, submitter: submitter(how) }, [line]);
      toast(`Linked ${displayPath(pick.path)} to ${what} of ${shortId(m.id)} (statement ${shortId(r.id)})`);
      pollNow();
      onClose();
    } catch (e) {
      const f = e instanceof ApiError ? e.failures : null;
      if (f) setRejected(f);
      else setError((e as Error).message);
    }
  };
  return (
    <Modal title={record != null ? `Link a file to record ${record} of ${shortId(m.id)}` : `Link a file to ${shortId(m.id)} as a whole`} onClose={onClose} wide>
      <p className="muted small">
        A statement of one line that names this manifest and links the content verified at the file you pick to{" "}
        {record != null ? "this record, or to an entry in it" : "the manifest as a whole, with no record"}. It changes no file, can be withdrawn, and stays in history.
      </p>
      <PathPicker pick={pick} onPick={setPick} />
      <div className="inline-form">
        {record != null && (
          <>
            <span>Entry (optional)</span>
            <input className="mono" value={entry} onChange={(e) => setEntry(e.target.value)} placeholder="$.formats[0]" title="A SQLite JSON path inside the record; it must name an element of it" />
          </>
        )}
        <span>Role (optional)</span>
        <input value={role} onChange={(e) => setRole(e.target.value)} placeholder="original" />
      </div>
      {pick && (
        <p className="small">
          Links <PathLink path={pick.path} /> to {what}
          {record != null && entry.trim() ? <span className="mono"> {entry.trim()}</span> : ""}
          {role.trim() ? ` as ${role.trim()}` : ""}.
        </p>
      )}
      {rejected && <RejectedLines rejected={rejected} remedy="" />}
      <ErrorBox error={error} />
      <div className="modal-foot">
        <button onClick={onClose}>Cancel</button>
        <button className="primary" disabled={!pick || pending} onClick={() => run(submit)}>
          Link
        </button>
      </div>
    </Modal>
  );
}
