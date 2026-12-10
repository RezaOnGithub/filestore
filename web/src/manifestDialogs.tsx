// Dialogs for manifests (DESIGN.md §12.1): treating files as manifests,
// and registering a converter.

import { useState } from "react";
import { ApiError, api } from "./api";
import { useApi, useApp } from "./state";
import type { ManifestRequest } from "./types";
import { baseName, byNameNewestFirst, displayPath, plural } from "./util";
import { ErrorBox, Modal } from "./widgets";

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
  const { toast, go, pollNow, status } = useApp();
  const converters = useApi(() => api.converters(), []);
  const [choice, setChoice] = useState("builtin:json");
  const [configText, setConfigText] = useState("{}");
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  const isConverter = choice.startsWith("converter:");
  const parsed = isConverter ? parseConfig(configText) : { config: {} };
  const what = paths.length === 1 ? displayPath(paths[0]) : plural(paths.length, "file");
  const submit = async () => {
    if (parsed.error) return;
    let req: ManifestRequest;
    if (isConverter) {
      const key = choice.slice("converter:".length);
      const i = key.indexOf("/");
      req = { converter: key.slice(0, i), version: key.slice(i + 1), config: parsed.config };
    } else req = { extractor: choice.slice("builtin:".length) as "json" | "jsonl" };
    setPending(true);
    setError(null);
    try {
      const r = await api.treatAsManifests(paths, req);
      const waits = status?.busy ? ` (it waits for scan #${status.busy.scan_id})` : "";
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
      <ErrorBox error={error} />
      <div className="modal-foot">
        <button onClick={onClose}>Cancel</button>
        <button className="primary" disabled={pending || !!parsed.error} onClick={submit}>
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
      setError({ text: (e as Error).message, conflict: e instanceof ApiError && e.status === 409 });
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
