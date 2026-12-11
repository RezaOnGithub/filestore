import { useState } from "react";
import { api } from "./api";
import { Blobs } from "./Blobs";
import { Browse } from "./Browse";
import { Bundles, damagedBundles } from "./Bundles";
import { Lineages } from "./Lineages";
import { Manifests } from "./Manifests";
import { History, Settings } from "./Misc";
import { Scans } from "./Scans";
import { Suggestions } from "./Suggestions";
import { Tags } from "./Tags";
import { AppProvider, useApi, useApp, useStatus } from "./state";
import type { Tab } from "./state";
import { fmtBytes } from "./util";
import { Ago, Modal, usePending } from "./widgets";

export function App() {
  return (
    <AppProvider>
      <Shell />
    </AppProvider>
  );
}

const TABS: [Tab, string][] = [
  ["browse", "Browse"],
  ["suggestions", "Suggestions"],
  ["scans", "Scans"],
  ["blobs", "Blobs"],
  ["bundles", "Bundles"],
  ["manifests", "Manifests"],
  ["lineages", "Lineages"],
  ["tags", "Tags"],
  ["history", "History"],
  ["settings", "Settings"],
];

/**
 * The frame and the view. It reads no status: what shows the status (the
 * root, the banners, the busy bar, the toasts) is a component of its own,
 * so that a status poll renders those and not the view, whose tables can
 * hold thousands of rows.
 */
function Shell() {
  const { nav, unauthorized } = useApp();
  if (unauthorized) return <Unauthorized />;
  return (
    <div className="app">
      <header>
        <span className="logo">Filestore</span>
        <RootPath />
        <StatusArea />
      </header>
      <BusyBar />
      <RootBanner />
      <RecoveredBanner />
      <Tabs />
      <main>
        <Unreachable />
        {nav.tab === "browse" && <Browse />}
        {nav.tab === "suggestions" && <Suggestions />}
        {nav.tab === "scans" && <Scans />}
        {nav.tab === "blobs" && <Blobs />}
        {nav.tab === "bundles" && <Bundles />}
        {nav.tab === "manifests" && <Manifests />}
        {nav.tab === "lineages" && <Lineages />}
        {nav.tab === "tags" && <Tags />}
        {nav.tab === "history" && <History />}
        {nav.tab === "settings" && <Settings />}
      </main>
      <Toasts />
    </div>
  );
}

/** The tabs, with the counts of suggestions and damaged bundles. */
function Tabs() {
  const { nav, go } = useApp();
  const sugg = useApi((signal) => api.suggestions(signal), []);
  const scanCount = sugg.data?.filter((s) => s.action.type === "scan").length ?? 0;
  const semCount = (sugg.data?.length ?? 0) - scanCount;
  const statements = useApi((signal) => api.statements(false, undefined, signal), []);
  const damaged = damagedBundles(statements.data).length;
  return (
    <nav className="tabs">
      {TABS.map(([t, label]) => (
        <button key={t} className={nav.tab === t ? "tab active" : "tab"} onClick={() => go({ tab: t })}>
          {label}
          {t === "suggestions" && scanCount > 0 && <span className="count">{scanCount}</span>}
          {t === "suggestions" && semCount > 0 && (
            <span className="count sem" title="semantic proposals">
              {semCount}
            </span>
          )}
          {t === "bundles" && damaged > 0 && (
            <span className="count damaged" title="Bundles damaged where they were last checked">
              {damaged} damaged
            </span>
          )}
        </button>
      ))}
    </nav>
  );
}

function RootPath() {
  const { status } = useStatus();
  return (
    <span className="root mono" title={`catalog: ${status?.info?.catalog ?? ""}`}>
      {status?.info?.root ?? "…"}
    </span>
  );
}

function RecoveredBanner() {
  const { status } = useStatus();
  if (!status || status.recovered === 0) return null;
  return (
    <div className="banner info">
      {status.recovered} scan(s) were interrupted by a previous process exit and are recorded as abandoned; their partial evidence is history only.
    </div>
  );
}

function Unreachable() {
  const { status } = useStatus();
  return status === null ? <div className="banner error">Cannot reach the Filestore server.</div> : null;
}

function Toasts() {
  const { toasts } = useStatus();
  return (
    <div className="toasts">
      {toasts.map((t) => (
        <div key={t.id} className={`toast ${t.kind}`}>
          {t.text}
        </div>
      ))}
    </div>
  );
}

/** Shown instead of every view while the server refuses this browser. */
function Unauthorized() {
  return (
    <div className="app">
      <header>
        <span className="logo">Filestore</span>
      </header>
      <main>
        <div className="banner error">
          This browser does not have a valid access token for this Filestore server. Open the URL that <span className="mono">filestore serve</span> printed when it started; it ends in{" "}
          <span className="mono">/#token=…</span>. The token is also in the file <span className="mono">token</span> in the catalog directory.
        </div>
      </main>
    </div>
  );
}

function StatusArea() {
  const { status } = useStatus();
  if (!status) return <span className="status-area" />;
  const last = status.last_scan;
  const queued = status.queued.length;
  return (
    <span className="status-area">
      {status.busy ? <span className="spinner" /> : <span className="idle-dot" />}
      {status.busy ? "scanning" : "idle"} · publication #{status.info?.publication_seq ?? 0}
      {last && (
        <span className="muted">
          · last scan #{last.scan_id} {last.outcome.replaceAll("_", " ")}
        </span>
      )}
      {queued > 0 && <span>· {queued} queued</span>}
      {status.info?.epoch && (
        <span className="muted" title={status.info.epoch.fs_context}>
          · epoch #{status.info.epoch.number}
        </span>
      )}
    </span>
  );
}

/** Progress of the running scan, which holds the catalog exclusively. */
function BusyBar() {
  const { go, toast, pollNow } = useApp();
  const { status } = useStatus();
  const p = status?.busy;
  if (!p) return null;
  const cancel = async () => {
    const r = await api.cancelScan(p.scan_id);
    toast(`Cancellation of scan #${p.scan_id}: ${r.cancelled}`);
    pollNow();
  };
  return (
    <div className="busy-bar">
      <span className="spinner dark" />
      <a href="#" onClick={(e) => (e.preventDefault(), go({ tab: "scans", scan: p.scan_id }))}>
        Scan #{p.scan_id} {p.operation ?? ""}
      </a>
      <span>
        {p.dirs_listed} dirs listed · {p.entries_seen} entries · {p.files_read} files read · {fmtBytes(p.bytes_read)}
        {p.problems ? ` · ${p.problems} problem(s)` : ""} · started <Ago ms={p.started_at} />
      </span>
      <span className="current mono" title={p.current}>
        {p.current}
      </span>
      <button onClick={cancel}>Cancel</button>
      <span className="muted small">The scan has exclusive use of the catalog; other views wait and show data as of publication #{status?.info?.publication_seq}.</span>
    </div>
  );
}

function RootBanner() {
  const { toast, pollNow } = useApp();
  const { status } = useStatus();
  const [confirm, setConfirm] = useState(false);
  const adopting = usePending();
  const pending = status?.info?.pending_root_change;
  if (!pending) return null;
  const adopt = async () => {
    try {
      await api.adoptRoot();
      toast("Adopted the new root identity; a new identity epoch has started");
      setConfirm(false);
      pollNow();
    } catch (e) {
      toast((e as Error).message, "error");
    }
  };
  return (
    <div className="banner caution">
      <b>Scans are blocked:</b> {pending.message}. The archive is not treated as deleted. <button onClick={() => setConfirm(true)}>Review adoption…</button>
      {confirm && (
        <Modal title="Adopt the new root identity?" onClose={() => setConfirm(false)}>
          <p>
            Previously: <span className="mono">{pending.previous_fs_context}</span>, root inode {pending.previous_root_ino}.<br />
            Now: <span className="mono">{pending.fs_context}</span>, root inode {pending.root_ino}.
          </p>
          <p>Adopting starts a new identity epoch. Earlier observations become history: no directory listing or verification carries over, because inode continuity cannot be assumed.</p>
          <p>
            Content identity does carry over: <b>Check</b> compares files with the content last verified at the same paths (plausible matches), and <b>Verify</b> recovers existing Blob IDs, tags, and
            revisions.
          </p>
          <p className="muted small">This prototype offers no candidate comparison report before adoption (see README).</p>
          <div className="modal-foot">
            <button onClick={() => setConfirm(false)}>Cancel</button>
            <button className="primary" disabled={adopting.pending} onClick={() => adopting.run(adopt)}>
              Adopt
            </button>
          </div>
        </Modal>
      )}
    </div>
  );
}
