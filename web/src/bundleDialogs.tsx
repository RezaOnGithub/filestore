// Dialogs for bundles (DESIGN.md §12.3): declaring a directory a bundle,
// and checking a bundle at a directory of the user's choice.

import { useState } from "react";
import type { ReactNode } from "react";
import { version } from "../package.json";
import { ApiError, api } from "./api";
import { useApi, useApp } from "./state";
import type { FilesBelow, Statement, StatementFailure, TreeNode } from "./types";
import { FAILURE_REASON, displayPath, plural, shortId } from "./util";
import { Ago, ErrorBox, Loading, Modal, StatementLink, usePending } from "./widgets";

/**
 * How the UI identifies itself as the submitter of the statements it makes
 * for the user (DESIGN.md §12.2): name, version, and a configuration that
 * says what it submitted.
 */
export function submitter(configuration: string) {
  return { name: "filestore-web", version, configuration };
}

/** Whether a listing issue is one no scan gets past: access denied. */
function denied(issue: string | null): boolean {
  return !!issue && /\b(EACCES|EPERM)\b/.test(issue);
}

/** Failing lines shown at most; the rest are counted. */
const SHOWN = 300;

/**
 * The directories at or below a directory whose contents the catalog has
 * not established: those a scan could list (`listable`: never listed,
 * changed since, or whose listing failed in passing), those whose access
 * is denied, and those on another filesystem.
 */
export function incompleteOf(d: FilesBelow | undefined) {
  const unlisted = d?.incomplete.filter((x) => x.status !== "boundary") ?? [];
  const boundaries = d?.incomplete.filter((x) => x.status === "boundary") ?? [];
  // A Verify lists a directory that was never listed, changed since, or
  // whose listing failed in passing (unstable, incomplete); not one whose
  // access is denied, until that is fixed.
  const listable = unlisted.filter((x) => !denied(x.issue));
  return { unlisted, boundaries, listable };
}

/**
 * The current bundles declared at `path`. Until the list of statements is
 * in, whether a bundle is declared there is unknown: `loaded` says when
 * it is, and a statement that depends on it waits.
 */
export function useBundlesAt(path: string) {
  const statements = useApi((signal) => api.statements(false, undefined, signal), []);
  const here = statements.data?.filter((s) => s.bundle && s.base === path) ?? [];
  return { here, loaded: !!statements.data, error: statements.error };
}

/** The files below a directory that a statement could not name by path, by reason, and the paths. */
export function UnresolvedFiles({ files }: { files: FilesBelow["files"] }) {
  const byReason = new Map<string, number>();
  for (const f of files) if (f.reason) byReason.set(f.reason, (byReason.get(f.reason) ?? 0) + 1);
  const failing = files.filter((f) => f.reason);
  return (
    <>
      {byReason.size > 0 && (
        <table className="mini">
          <tbody>
            {[...byReason].map(([reason, n]) => (
              <tr key={reason}>
                <td className="num">{n}</td>
                <td className="mono small">{reason}</td>
                <td className="small">{FAILURE_REASON[reason] ?? ""}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {failing.length > 0 && (
        <div className="scroll-box">
          <table className="mini wide">
            <tbody>
              {failing.slice(0, SHOWN).map((f) => (
                <tr key={f.path}>
                  <td className="small">{f.path}</td>
                  <td className="small muted">{f.message}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {failing.length > SHOWN && <div className="muted small">… and {failing.length - SHOWN} more</div>}
        </div>
      )}
    </>
  );
}

/**
 * The directories at or below the one asked about that are not completely
 * listed, as a warning whose consequence `effect` says, with the Verify
 * that could list them; and those on another filesystem.
 */
export function IncompleteDirs({ d, effect }: { d: FilesBelow; effect: ReactNode }) {
  const { unlisted, boundaries, listable } = incompleteOf(d);
  const n = d.incomplete_total - boundaries.length;
  return (
    <>
      {unlisted.length > 0 && (
        <div className="note">
          <p>
            {plural(n, "directory", "directories")} at or below it {n === 1 ? "is" : "are"} not completely listed. Files in them are unknown to the catalog: {effect}
          </p>
          <ul className="plain">
            {unlisted.slice(0, 10).map((x) => (
              <li key={x.path} className="small">
                {x.path === "" ? "the directory itself" : x.path} ({x.status}
                {x.issue && denied(x.issue) ? `; access to it was denied: ${x.issue}` : x.issue ? `; its last listing failed: ${x.issue}` : ""})
              </li>
            ))}
            {unlisted.length > 10 && <li className="small muted">…</li>}
          </ul>
          {listable.length > 0 && (
            <p className="small">A Verify of the directory lists {listable.length === unlisted.length ? "them" : "those not denied"}, so that the catalog knows their files.</p>
          )}
          {listable.length < unlisted.length && <p className="small">A scan will not list a directory whose access is denied until its permissions allow it.</p>}
        </div>
      )}
      {boundaries.length > 0 && (
        <p className="muted small">
          {plural(boundaries.length, "directory", "directories")} on another filesystem {boundaries.length === 1 ? "is" : "are"} not entered; a statement cannot name their files:{" "}
          {boundaries.map((x) => x.path).join(", ")}.
        </p>
      )}
    </>
  );
}

/**
 * The current bundles declared here. With exactly one that `canReplace`
 * accepts, it offers to replace it (`replace`); otherwise it says that a
 * new bundle is declared alongside them.
 */
export function BundlesHere({
  here,
  canReplace,
  replace,
  setReplace,
}: {
  here: Statement[];
  canReplace(s: Statement): boolean;
  replace: boolean;
  setReplace(on: boolean): void;
}) {
  if (here.length === 1 && canReplace(here[0]))
    return (
      <div className="note">
        <p>
          A current bundle is declared here already: <StatementLink id={here[0].id} />, {plural(here[0].links, "file")}, by {here[0].submitter.name}, declared <Ago ms={here[0].created_at} />
          {here[0].manifest ? "" : ", without a manifest"}.
        </p>
        <label>
          <input type="checkbox" checked={replace} onChange={(e) => setReplace(e.target.checked)} /> Replace it: the new bundle supersedes it, which stays in history
        </label>
        {!replace && <p className="small">The new bundle is declared alongside it: both stay current.</p>}
      </div>
    );
  if (here.length > 0)
    return (
      <p className="note">
        {plural(here.length, "current bundle is", "current bundles are")} declared here already ({here.map((s) => `${shortId(s.id)}${s.manifest ? ", with a manifest" : ""}`).join("; ")}). This
        declares another alongside {here.length === 1 ? "it" : "them"}.
      </p>
    );
  return null;
}

/** A statement the server rejected: its failing lines, from `failures`, and `remedy`. */
export function RejectedLines({ rejected, remedy }: { rejected: { failures: StatementFailure[]; total: number }; remedy: ReactNode }) {
  return (
    <div className="error-box">
      <p>
        The server rejected the statement, and nothing was recorded: {remedy} {plural(rejected.total, "failure")}
        {rejected.total > rejected.failures.length ? ` (the first ${rejected.failures.length} listed)` : ""}:
      </p>
      <div className="scroll-box">
        <table className="mini wide">
          <tbody>
            {rejected.failures.slice(0, SHOWN).map((f, i) => (
              <tr key={i}>
                <td className="num small">line {f.line}</td>
                <td className="small">{f.path ?? ""}</td>
                <td className="mono small">{f.reason}</td>
                <td className="small">{f.message}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}

/**
 * Declare directory `path` a bundle: one `path` line for every file below
 * it. Before submitting, says how many files the bundle will hold and which
 * would not resolve, and why; then it offers a Verify of the directory and
 * does not submit. Directories below that are not completely listed are a
 * warning: their files are unknown and will not be part of the bundle, and
 * a Verify is offered where one could list them. The server decides: a
 * rejection lists its failing lines, with the same remedy.
 */
export function DeclareBundleDialog({ path, onClose }: { path: string; onClose(): void }) {
  const { runScan, toast, go, pollNow } = useApp();
  const files = useApi((signal) => api.files(path, signal), [path]);
  // Current bundles declared at this directory: one can be replaced.
  const bundles = useBundlesAt(path);
  const here = bundles.here;
  const [replace, setReplace] = useState(true);
  const replaces = here.length === 1 && replace ? here[0].id : undefined;
  // A rejection holds while the list is the one it was made from; once
  // the list is fetched again (after a scan), it says what is right.
  const [rejection, setRejected] = useState<{ failures: StatementFailure[]; total: number; of: FilesBelow } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  const d = files.data;
  const rejected = rejection && rejection.of === d ? rejection : null;
  const { unlisted, listable } = incompleteOf(d);
  // Until the list of statements is in, whether a bundle is declared here
  // already is unknown: declaring waits for it.
  const blocked = !d || d.total === 0 || d.truncated || d.unresolved > 0 || !bundles.loaded;
  const mustVerify = !!d && (d.unresolved > 0 || !!rejected);
  const offerVerify = mustVerify || listable.length > 0;

  const verify = async () => {
    setRejected(null);
    setError(null);
    await runScan("verify", [{ path, kind: "dir", depth: null }]);
  };
  const declare = async () => {
    if (!d || blocked) return;
    setPending(true);
    setError(null);
    try {
      const r = await api.submitStatement(
        { filestore_links: 1, submitter: submitter(DECLARE), base: path, bundle: true, ...(replaces ? { replaces } : {}) },
        d.files.map((f) => ({ path: f.path })),
      );
      toast(
        r.replaces
          ? `Declared bundle ${shortId(r.id)} of ${plural(r.links, "file")} at ${displayPath(path)}, replacing ${shortId(r.replaces)}`
          : `Declared bundle ${shortId(r.id)} of ${plural(r.links, "file")} at ${displayPath(path)}`,
      );
      pollNow();
      onClose();
      go({ tab: "bundles", bundle: r.id });
    } catch (e) {
      const f = e instanceof ApiError ? e.failures : null;
      if (f) setRejected({ ...f, of: d });
      else setError((e as Error).message);
    } finally {
      setPending(false);
    }
  };

  return (
    <Modal title={`Declare ${displayPath(path)} a bundle`} onClose={onClose} wide>
      <p className="muted small">
        A bundle fixes the layout of these files: each path below the directory with the content verified there now. It can be checked later wherever the directory is, and is damaged
        when a file changes or goes missing. Declaring records a link statement in the catalog and changes no file; it can be withdrawn, and stays in history.
      </p>
      <ErrorBox error={error ?? files.error} />
      <ErrorBox error={bundles.error && `Cannot tell whether a bundle is declared here already: ${bundles.error}`} />
      {!d ? (
        <Loading what="the files below" />
      ) : d.total === 0 ? (
        <p>There are no files below {displayPath(path)} as far as the catalog knows: nothing to declare.</p>
      ) : (
        <>
          <p>
            The bundle will hold <b>{plural(d.total, "file")}</b>
            {d.unresolved > 0 ? (
              <>
                , and <b className="warn">{d.unresolved} would not resolve</b>: a statement names a file by path only where a full read verified it and nothing since has qualified that.
              </>
            ) : (
              <>, every one verified and unchanged since.</>
            )}
          </p>
          {d.truncated && <p className="note">That is more than the UI can declare at once ({d.files.length.toLocaleString()} are listed). Use <span className="mono">filestore link</span> for a directory this large.</p>}
          <UnresolvedFiles files={d.files} />
          <IncompleteDirs d={d} effect="they will not be part of the bundle; if they appear there later, a check of the bundle reports them as added." />
          {!bundles.loaded && !bundles.error && <p className="muted small">Looking up the bundles declared here…</p>}
          <BundlesHere here={here} canReplace={() => true} replace={replace} setReplace={setReplace} />
          {d.others > 0 && <p className="muted small">{plural(d.others, "entry", "entries")} below that {d.others === 1 ? "is" : "are"} not a regular file (symlinks, special files) will not be part of it.</p>}
        </>
      )}
      {rejected && <RejectedLines rejected={rejected} remedy="the evidence changed since this list was made." />}
      {mustVerify && (
        <p className="note">
          Verify the directory to read every file below it in full and list every directory, then declare again. Nothing is declared until every file resolves.
        </p>
      )}
      <div className="modal-foot">
        <button onClick={onClose}>Cancel</button>
        {offerVerify && (
          <button className={mustVerify ? "primary" : ""} onClick={verify} title="Full read of every file below, and a listing of every directory">
            Verify {displayPath(path)}
          </button>
        )}
        <button className={mustVerify ? "" : "primary"} disabled={blocked || pending || !!rejected} onClick={declare}>
          {unlisted.length > 0 ? "Declare without them" : "Declare bundle"}
        </button>
      </div>
    </Modal>
  );
}

/** What the Declare dialog says it submitted, as its configuration. */
const DECLARE = "declare a directory: every current file below base, by path";

/** A directory tree to pick one directory from: current directories only. */
function PickerNode({ node, depth, picked, onPick }: { node: { name: string; path: string; has_subdirs: boolean }; depth: number; picked: string | null; onPick(p: string): void }) {
  const [open, setOpen] = useState(depth === 0);
  const children = useApi((signal) => (open ? api.tree(node.path, signal) : Promise.resolve([] as TreeNode[])), [open, node.path]);
  return (
    <div>
      <div className={picked === node.path ? "tree-row active" : "tree-row"} style={{ paddingLeft: 4 + depth * 14 }} onClick={() => onPick(node.path)} onDoubleClick={() => setOpen(!open)}>
        <span
          className="twisty"
          onClick={(e) => {
            e.stopPropagation();
            setOpen(!open);
          }}
        >
          {node.has_subdirs ? (open ? "▾" : "▸") : ""}
        </span>
        <span className="tree-name">{node.name}</span>
      </div>
      {open && children.data?.map((c) => <PickerNode key={c.path} node={c} depth={depth + 1} picked={picked} onPick={onPick} />)}
    </div>
  );
}

/** Pick one current directory from a tree of them. */
export function DirPicker({ picked, onPick }: { picked: string | null; onPick(p: string): void }) {
  return (
    <div className="picker-tree">
      <PickerNode node={{ name: "/", path: "", has_subdirs: true }} depth={0} picked={picked} onPick={onPick} />
    </div>
  );
}

/**
 * Check or Verify bundle `bundle` at a directory the user picks: how a
 * bundle that moved is checked where it is now.
 */
export function CheckAtDialog({ bundle, label, onClose }: { bundle: string; label: string; onClose(): void }) {
  const { runScan } = useApp();
  const [picked, setPicked] = useState<string | null>(null);
  const [operation, setOperation] = useState<"check" | "verify">("check");
  const { pending, run: once } = usePending();
  const run = async () => {
    if (picked == null) return;
    await runScan(operation, [{ path: picked, kind: "dir", depth: null }], bundle);
    onClose();
  };
  return (
    <Modal title={`Check bundle ${label} at…`} onClose={onClose} wide>
      <p className="muted small">
        A bundle has no location of its own: it can be checked at any directory, for example where it was moved. The scan compares the file at each of the bundle's paths under the directory
        with the bundle's Blob for that path, and reports every path, and the files the bundle does not list.
      </p>
      <DirPicker picked={picked} onPick={setPicked} />
      <div className="inline-form">
        <span>at</span> <span className="mono">{picked == null ? "choose a directory" : displayPath(picked)}</span>
      </div>
      <div className="inline-form">
        <label className="radio inline">
          <input type="radio" checked={operation === "check"} onChange={() => setOperation("check")} /> Check: full reads up to 1 MiB, samples above (plausibly intact at best)
        </label>
        <label className="radio inline">
          <input type="radio" checked={operation === "verify"} onChange={() => setOperation("verify")} /> Verify: every file read in full
        </label>
      </div>
      <div className="modal-foot">
        <button onClick={onClose}>Cancel</button>
        <button className="primary" disabled={picked == null || pending} onClick={() => once(run)}>
          {operation === "check" ? "Check" : "Verify"} the bundle here
        </button>
      </div>
    </Modal>
  );
}
