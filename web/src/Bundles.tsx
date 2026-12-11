// The Bundles tab (DESIGN.md §12.3): current bundles, where each was
// declared and checked, the latest check at each base with its report, and
// the actions on a bundle. A bundle has no name: it is shown by its base
// paths, the short form of its statement ID, and its submitter.

import { useState } from "react";
import { api } from "./api";
import { CheckAtDialog } from "./bundleDialogs";
import { useApi, useApp, useScan } from "./state";
import type { BundleCheck, BundleReport, Statement } from "./types";
import { OUTCOME_LABEL, displayPath, fmtTime, plural, shortId } from "./util";
import { Ago, BlobLink, CheckState, ErrorBox, LinkTarget, Loading, ManifestLink, Modal, PathLink, StatementLink, usePending } from "./widgets";

/** A base where a bundle occurs: where it was declared, and where it was checked. */
export interface BundleBase {
  base: string;
  declared: boolean;
  /** The latest check there, if any. */
  check: BundleCheck | null;
}

/**
 * The declared base first, then the bases where it was checked, by path.
 * A base whose latest check was dismissed only `withDismissed`.
 */
export function basesOf(s: Statement, withDismissed = false): BundleBase[] {
  const out: BundleBase[] = [];
  if (s.base != null) out.push({ base: s.base, declared: true, check: s.checks.find((c) => c.base === s.base) ?? null });
  for (const c of s.checks) if (c.base !== s.base) out.push({ base: c.base, declared: false, check: c });
  return withDismissed ? out : out.filter((b) => !b.check?.dismissed);
}

/** Current bundles damaged where last checked: a latest check says so, and it was not dismissed. */
export function damagedBundles(list: Statement[] | undefined): Statement[] {
  return (list ?? []).filter((s) => s.bundle && s.status === "current" && s.checks.some((c) => c.state === "damaged" && !c.dismissed));
}

/** Opens a directory in Browse. */
export function DirLink({ path }: { path: string }) {
  const { go } = useApp();
  return (
    <a
      href="#"
      className="path-link"
      title={`Open ${displayPath(path)} in Browse`}
      onClick={(e) => {
        e.preventDefault();
        e.stopPropagation();
        go({ tab: "browse", path, sel: null });
      }}
    >
      {displayPath(path)}
    </a>
  );
}

function submitterText(s: Statement): string {
  return `${s.submitter.name} ${s.submitter.version}`;
}

/**
 * What a statement's detail depends on, as a key: its entry in the list
 * (status, checks, their flags) and the latest publication, which alone
 * changes the files that hold its Blobs. The detail, 210 bytes a line, is
 * fetched again only when this changes, not on every change of the
 * catalog.
 */
function detailVersion(list: Statement[] | undefined, id: string, seq: number | undefined): string {
  const s = list?.find((x) => x.id === id);
  return JSON.stringify([seq ?? 0, s ? [s.status, s.replaced_by, s.checks] : null]);
}

export function Bundles() {
  const { nav, go } = useApp();
  const { publicationSeq } = useScan();
  const [history, setHistory] = useState(false);
  const list = useApi((signal) => api.statements(history, undefined, signal), [history]);
  const bundles = list.data?.filter((s) => s.bundle) ?? [];
  const damaged = damagedBundles(list.data);
  return (
    <div className="split bundles">
      <div className="split-main">
        <div className="toolbar">
          <label title="Also list bundles that were withdrawn or superseded by another statement, and the bases whose check was dismissed; they stay in history">
            <input type="checkbox" checked={history} onChange={(e) => setHistory(e.target.checked)} /> show history: withdrawn and superseded bundles, dismissed checks
          </label>
          <span className="muted small">A bundle fixes the layout of a group of files. Declare one from a directory in Browse; check it wherever the files are.</span>
        </div>
        {damaged.length > 0 && (
          <div className="banner error">
            <b>{plural(damaged.length, "bundle is", "bundles are")} damaged</b> where last checked: a file changed or went missing. No scan repairs that; restore the files, then check the bundle
            again.
          </div>
        )}
        {!list.data ? (
          list.error ? <ErrorBox error={list.error} /> : <Loading what="bundles" />
        ) : (
          <table className="entries">
            <thead>
              <tr>
                <th>Bundle</th>
                <th>Bases and latest checks</th>
                <th className="num">Files</th>
                <th>Submitter</th>
                <th>Declared</th>
              </tr>
            </thead>
            <tbody>
              {bundles.map((s) => (
                <tr key={s.id} className={[nav.bundle === s.id ? "sel" : "", s.status === "current" ? "" : "gone"].join(" ")} onClick={() => go({ bundle: s.id })}>
                  <td>
                    <StatementLink id={s.id} />
                    {s.status !== "current" && <div className="muted small">{s.status}</div>}
                  </td>
                  <td className="wrap">
                    {basesOf(s, history).map((b) => (
                      <div key={b.base}>
                        <DirLink path={b.base} /> <CheckState check={b.check} />
                        {b.declared && <span className="muted small"> · declared here</span>}
                      </div>
                    ))}
                    {basesOf(s, history).length === 0 && <span className="muted">{basesOf(s, true).length ? "every base dismissed" : "no base: never checked"}</span>}
                  </td>
                  <td className="num">{s.links.toLocaleString()}</td>
                  <td className="small" title={`configuration: ${s.submitter.configuration}`}>
                    {submitterText(s)}
                  </td>
                  <td>
                    <Ago ms={s.created_at} />
                  </td>
                </tr>
              ))}
              {bundles.length === 0 && (
                <tr>
                  <td colSpan={5} className="muted pad">
                    {history ? "No bundles have been declared." : "No current bundles. Select a directory in Browse and choose Declare bundle…"}
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        )}
      </div>
      <aside className="split-side">
        {nav.bundle ? (
          <BundlePanel id={nav.bundle} history={history} version={detailVersion(list.data, nav.bundle, publicationSeq)} />
        ) : (
          <div className="muted pad">Select a bundle.</div>
        )}
      </aside>
    </div>
  );
}

/** Rows of a long list shown before "show all". */
const ROWS = 300;

function BundlePanel({ id, history, version }: { id: string; history: boolean; version: string }) {
  const { runScan, toast, pollNow } = useApp();
  const st = useApi((signal) => api.statement(id, signal), [id], false, version);
  const [dialog, setDialog] = useState<null | "check-at" | "withdraw" | { dismiss: BundleBase }>(null);
  const [allLines, setAllLines] = useState(false);
  const { pending, run } = usePending();
  if (!st.data) return st.error ? <ErrorBox error={st.error} /> : <Loading what="bundle" />;
  const s = st.data;
  const current = s.status === "current";
  const bases = basesOf(s, history);
  const hidden = basesOf(s, true).length - bases.length;
  const label = `${shortId(s.id)}${s.base != null ? ` (${displayPath(s.base)})` : ""}`;
  const dismiss = async (b: BundleBase) => {
    if (!b.check) return;
    try {
      await api.dismissCheck(s.id, b.base, b.check.scan);
      toast(`The bundle is no longer shown at ${displayPath(b.base)}; the check stays in history`);
      setDialog(null);
      pollNow();
    } catch (e) {
      toast((e as Error).message, "error");
    }
  };
  const undo = async (b: BundleBase) => {
    try {
      await api.undoDismissal(s.id, b.base);
      toast(`The bundle is shown at ${displayPath(b.base)} again`);
      pollNow();
    } catch (e) {
      toast((e as Error).message, "error");
    }
  };
  const withdraw = async () => {
    try {
      await api.withdrawStatement(s.id);
      toast(`Withdrew ${s.bundle ? "bundle" : "statement"} ${shortId(s.id)}; it stays in history`);
      setDialog(null);
      pollNow();
    } catch (e) {
      toast((e as Error).message, "error");
    }
  };
  const lines = allLines ? s.lines : s.lines.slice(0, ROWS);
  return (
    <div className="detail">
      <h3>
        {s.bundle ? "Bundle" : "Statement"} <span className="mono">{shortId(s.id)}</span>
      </h3>
      <div className="muted mono small">{s.id}</div>
      <p>
        {current ? (
          "Current."
        ) : s.status === "withdrawn" ? (
          <>
            <b>Withdrawn</b> <Ago ms={s.withdrawn_at} />: its links no longer count, and it cannot be checked.
          </>
        ) : (
          <>
            <b>Superseded</b> by {s.replaced_by && <StatementLink id={s.replaced_by} />}: its links no longer count.
          </>
        )}{" "}
        {s.bundle ? "Declared" : "Recorded"} <Ago ms={s.created_at} /> by <span title={`configuration: ${s.submitter.configuration}`}>{submitterText(s)}</span>, {plural(s.links, s.bundle ? "file" : "link")}
        {s.manifest && (
          <>
            , about manifest <ManifestLink id={s.manifest} />
          </>
        )}
        {!s.bundle && s.base != null ? `, paths relative to ${displayPath(s.base)}` : ""}
        {s.evaluated_seq != null ? `, paths resolved against publication #${s.evaluated_seq}` : ""}
        {s.replaces && (
          <>
            ; it replaced <StatementLink id={s.replaces} />
          </>
        )}
        .
      </p>
      {current && (
        <div className="toolbar">
          {s.bundle && (
            <button onClick={() => setDialog("check-at")} title="Check or Verify the bundle at a directory you choose, for example where it was moved">
              Check at…
            </button>
          )}
          <button onClick={() => setDialog("withdraw")}>Withdraw…</button>
        </div>
      )}
      {s.bundle && (
        <div className="card">
          <div className="card-head">
            <b>Where it occurs</b> <span className="muted">(where it was declared, and where it was checked)</span>
          </div>
          {bases.length === 0 && hidden === 0 && <p className="muted">Declared without a base and never checked. Use Check at… to check it at a directory.</p>}
          {hidden > 0 && <p className="muted small">{plural(hidden, "base whose check was dismissed is", "bases whose checks were dismissed are")} not shown; “show history” lists them.</p>}
          {bases.map((b) => (
            <div key={b.base} className="base-row">
              <div>
                <DirLink path={b.base} /> <CheckState check={b.check} />
                {b.declared && <span className="muted small"> · declared here</span>}
                {current && (
                  <span className="toolbar inline">
                    <button onClick={() => runScan("check", [{ path: b.base, kind: "dir", depth: null }], s.id)} title="Compare each file with the bundle's Blob: full reads up to 1 MiB, samples above">
                      Check
                    </button>
                    <button onClick={() => runScan("verify", [{ path: b.base, kind: "dir", depth: null }], s.id)} title="Read every file of the bundle in full">
                      Verify
                    </button>
                    {b.check && !b.check.dismissed && (b.check.state === "damaged" || b.check.state === "unresolved") && (
                      <button onClick={() => setDialog({ dismiss: b })} title="Stop showing the bundle here, for a check at the wrong directory or one the bundle left">
                        Dismiss…
                      </button>
                    )}
                    {b.check?.dismissed && (
                      <button disabled={pending} onClick={() => run(() => undo(b))} title="Show the bundle here again">
                        Undo dismissal
                      </button>
                    )}
                  </span>
                )}
              </div>
              {b.check ? <CheckReport check={b.check} /> : <p className="muted small">Not checked here: no state is claimed until a check of the bundle at this directory.</p>}
            </div>
          ))}
        </div>
      )}
      <div className="card">
        <div className="card-head">
          <b>Lines</b>{" "}
          <span className="muted">
            {s.bundle ? "path → Blob" : "Blob"}
            {s.manifest ? ", the record it names and its value" : ""}
            {s.bundle ? ", and the files that hold it where the bundle occurs" : ""}
          </span>
        </div>
        <table className="mini wide">
          <tbody>
            {lines.map((l) => (
              <tr key={l.ordinal}>
                {s.bundle && <td className="small">{l.path}</td>}
                <td>
                  <BlobLink id={l.blob} />
                </td>
                <td className="small muted">{l.role ?? ""}</td>
                {s.manifest && (
                  <td className="small">
                    <LinkTarget link={{ ...l, manifest: s.manifest }} withManifest={false} limit={70} />
                  </td>
                )}
                <td className="small">
                  {l.files.map((f) => (
                    <div key={f}>
                      <PathLink path={f} />
                    </div>
                  ))}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
        {s.lines.length > ROWS && (
          <button className="link" onClick={() => setAllLines(!allLines)}>
            {allLines ? "show fewer" : `show all ${s.lines.length.toLocaleString()} lines`}
          </button>
        )}
      </div>
      {dialog === "check-at" && <CheckAtDialog bundle={s.id} label={label} onClose={() => setDialog(null)} />}
      {dialog && typeof dialog === "object" && (
        <Modal title={`Dismiss the check at ${displayPath(dialog.dismiss.base)}?`} onClose={() => setDialog(null)}>
          <p>
            Stop showing this bundle at <span className="mono">{displayPath(dialog.dismiss.base)}</span>. The check stays in history; checking the bundle here again shows it again.
          </p>
          <p className="muted small">
            For a check made at the wrong directory, or at one the bundle has left. The base is then not counted as damaged, not marked in Browse, and not proposed for a check; “show
            history” lists it, with an undo.
          </p>
          <div className="modal-foot">
            <button onClick={() => setDialog(null)}>Cancel</button>
            <button className="primary" disabled={pending} onClick={() => run(() => dismiss(dialog.dismiss))}>
              Dismiss
            </button>
          </div>
        </Modal>
      )}
      {dialog === "withdraw" && (
        <Modal title={`Withdraw ${s.bundle ? "bundle" : "statement"} ${shortId(s.id)}?`} onClose={() => setDialog(null)}>
          <p>
            Its links stop counting: files no longer show them{s.bundle ? ", and the bundle can no longer be checked" : ""}. Nothing in the tree changes, and the statement is not
            deleted: it stays in history{s.bundle ? " with its checks (the History tab, and here with “show history”)" : " (the History tab)"}.
          </p>
          <div className="modal-foot">
            <button onClick={() => setDialog(null)}>Cancel</button>
            <button className="primary" disabled={pending} onClick={() => run(withdraw)}>
              Withdraw
            </button>
          </div>
        </Modal>
      )}
    </div>
  );
}

const ORDER = { changed: 0, missing: 1, unresolved: 2, sample_match: 3, verified_match: 4 };

/** The report of a bundle check: each path's outcome and reason, added files, structural differences, unlisted directories. */
function CheckReport({ check }: { check: BundleCheck }) {
  const { go } = useApp();
  // A check's report never changes: fetched once per check.
  const r = useApi((signal) => api.bundleCheck(check.scan, signal), [check.scan], false);
  const [all, setAll] = useState(false);
  const c = check.counts;
  const summary = [
    `${c.verified_match} verified match`,
    c.sample_match ? `${c.sample_match} sample match` : "",
    c.changed ? `${c.changed} changed` : "",
    c.missing ? `${c.missing} missing` : "",
    c.unresolved ? `${c.unresolved} unresolved` : "",
  ]
    .filter(Boolean)
    .join(", ");
  return (
    <div className="small">
      <div>
        {plural(c.expected, "path")}: {summary}
        {c.added ? `; ${c.added} added` : ""}.{" "}
        <a
          href="#"
          onClick={(e) => {
            e.preventDefault();
            go({ tab: "scans", scan: check.scan });
          }}
        >
          scan #{check.scan}
        </a>
        , published as #{check.publication_seq}
        {check.checked_at ? `, ${fmtTime(check.checked_at)}` : ""}.
      </div>
      {!r.data ? r.error ? <ErrorBox error={r.error} /> : <Loading what="report" /> : <ReportBody report={r.data.report} all={all} setAll={setAll} />}
    </div>
  );
}

function ReportBody({ report, all, setAll }: { report: BundleReport; all: boolean; setAll(v: boolean): void }) {
  const paths = [...report.paths].sort((a, b) => ORDER[a.outcome] - ORDER[b.outcome] || (a.path < b.path ? -1 : 1));
  const notMatching = paths.filter((p) => p.outcome !== "verified_match" && p.outcome !== "sample_match").length;
  const shown = all ? paths : paths.slice(0, Math.max(notMatching, Math.min(paths.length, 20)));
  return (
    <div className="scroll-box">
      <table className="mini wide">
        <tbody>
          {shown.map((p) => (
            <tr key={p.path}>
              <td>{p.path}</td>
              <td className={`nowrap oc-${p.outcome}`}>{OUTCOME_LABEL[p.outcome]}</td>
              <td className="muted">
                {p.reason ?? ""}
                {p.found && (
                  <>
                    {" "}
                    (found <BlobLink id={p.found} />)
                  </>
                )}
                {p.kind && ` (a ${p.kind})`}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      {shown.length < paths.length && (
        <button className="link" onClick={() => setAll(true)}>
          show all {paths.length.toLocaleString()} paths
        </button>
      )}
      {report.added.length > 0 && (
        <div>
          <b>Added</b> (files the bundle does not list): {report.added.slice(0, 50).join(", ")}
          {report.added.length > 50 ? `, and ${report.added.length - 50} more` : ""}
        </div>
      )}
      {report.structure.length > 0 && (
        <div>
          <b>Structural differences:</b>{" "}
          {report.structure
            .map((x) => `${x.path}: ${x.kind ?? "unknown type"}${x.expected === "dir" ? " where the bundle has a directory" : ", not expected"}`)
            .join("; ")}
        </div>
      )}
      {report.unlisted.length > 0 && (
        <div>
          <b>Not listed</b> (contents not established; paths below are unresolved, not missing): {report.unlisted.map((u) => (u === "" ? "the base itself" : u)).join(", ")}
        </div>
      )}
    </div>
  );
}
