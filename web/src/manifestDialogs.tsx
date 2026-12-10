// Dialogs for manifests (DESIGN.md §12.1): registering a converter.

import { useState } from "react";
import { ApiError, api } from "./api";
import { useApp } from "./state";
import { baseName } from "./util";
import { Modal } from "./widgets";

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
