import { useEffect, useState } from "react";
import type { ReactNode } from "react";
import { useApp } from "./state";
import type { Assignment, BundleCheck, Status } from "./types";
import { BUNDLE_STATE_HELP, BUNDLE_STATE_LABEL, STATUS_HELP, STATUS_LABEL, ago, displayPath, fmtTime, parentPath, shortId } from "./util";

export function Badge({ status, issue }: { status: Status; issue?: boolean }) {
  return (
    <span className={`badge st-${status}`} title={STATUS_HELP[status]}>
      {STATUS_LABEL[status] ?? status}
      {issue && <span className="badge-issue" title="The last attempt failed; this is last-known evidence">!</span>}
    </span>
  );
}

/** Relative time that stays current; the absolute time is in the tooltip. */
export function Ago({ ms }: { ms: number | null | undefined }) {
  const [, setNow] = useState(0);
  useEffect(() => {
    const t = setInterval(() => setNow((n) => n + 1), 30_000);
    return () => clearInterval(t);
  }, []);
  if (ms == null) return <span className="muted">—</span>;
  return <span title={fmtTime(ms)}>{ago(ms)}</span>;
}

export function BlobLink({ id, full }: { id: string | null | undefined; full?: boolean }) {
  const { go } = useApp();
  if (!id) return <span className="muted">—</span>;
  return (
    <a
      className="mono blob-link"
      href="#"
      title={id}
      onClick={(e) => {
        e.preventDefault();
        e.stopPropagation();
        go({ tab: "blobs", blob: id });
      }}
    >
      {full ? id : shortId(id)}
    </a>
  );
}

/** Link that opens Browse at a path's directory with the entry selected. */
export function PathLink({ path, children }: { path: string; children?: ReactNode }) {
  const { go } = useApp();
  return (
    <a
      href="#"
      className="path-link"
      title={displayPath(path)}
      onClick={(e) => {
        e.preventDefault();
        e.stopPropagation();
        go({ tab: "browse", path: parentPath(path), sel: path });
      }}
    >
      {children ?? displayPath(path)}
    </a>
  );
}

export function TagChips({ tags, dim, onRemove }: { tags: Assignment[]; dim?: boolean; onRemove?: (a: Assignment) => void }) {
  if (!tags.length) return null;
  return (
    <span className={dim ? "tags dim" : "tags"} title={dim ? "Tags of the expected content; this file's content is not verified" : undefined}>
      {tags.map((t) => (
        <span key={t.hierarchy} className="tag" title={`${t.hierarchy_name}: ${t.tag_path}`}>
          <span className="tag-h">{t.hierarchy_name}</span>
          {t.tag_path}
          {onRemove && (
            <button className="tag-x" title="Remove this tag" onClick={() => onRemove(t)}>
              ×
            </button>
          )}
        </span>
      ))}
    </span>
  );
}

export function Modal({ title, onClose, children, wide }: { title: string; onClose(): void; children: ReactNode; wide?: boolean }) {
  return (
    <div className="modal-back" onMouseDown={onClose}>
      <div className={wide ? "modal wide" : "modal"} onMouseDown={(e) => e.stopPropagation()}>
        <div className="modal-head">
          <b>{title}</b>
          <button className="icon" onClick={onClose} title="Close">
            ×
          </button>
        </div>
        <div className="modal-body">{children}</div>
      </div>
    </div>
  );
}

export function ErrorBox({ error }: { error: string | null | undefined }) {
  if (!error) return null;
  return <div className="error-box">{error}</div>;
}

export function Loading({ what }: { what?: string }) {
  const { busy, status } = useApp();
  return (
    <div className="muted pad">
      {busy
        ? `Waiting for scan #${status?.busy?.scan_id} to release the catalog${what ? ` (${what})` : ""}…`
        : `Loading${what ? ` ${what}` : ""}…`}
    </div>
  );
}

/** Whether the Verify buttons also ask for thumbnails: one setting for the whole UI, remembered by the browser. */
export function ThumbnailToggle() {
  const { withThumbnails, setWithThumbnails } = useApp();
  return (
    <label
      className="toggle"
      title="Verify also makes a thumbnail of each image, PDF, and audio or video file it reads, unless its content has one already. Inventory and Check never do."
    >
      <input type="checkbox" checked={withThumbnails} onChange={(e) => setWithThumbnails(e.target.checked)} /> with thumbnails
    </label>
  );
}

export function Outcome({ outcome, state }: { outcome: string | null; state?: string }) {
  const label = outcome ?? state ?? "";
  return <span className={`outcome oc-${label}`}>{label.replaceAll("_", " ")}</span>;
}

/** A bundle, by the short form of its statement ID; opens it in Bundles. */
export function StatementLink({ id }: { id: string }) {
  const { go } = useApp();
  return (
    <a
      className="mono blob-link"
      href="#"
      title={id}
      onClick={(e) => {
        e.preventDefault();
        e.stopPropagation();
        go({ tab: "bundles", bundle: id });
      }}
    >
      {shortId(id)}
    </a>
  );
}

/** A bundle's state at a base, from its latest check there; "not checked" without one. */
export function BundleStateBadge({ check }: { check: BundleCheck | null | undefined }) {
  if (!check) return <span className="bstate bs-none" title="The bundle was declared here and never checked here: no state is claimed">not checked</span>;
  return (
    <span className={`bstate bs-${check.state}`} title={BUNDLE_STATE_HELP[check.state]}>
      {BUNDLE_STATE_LABEL[check.state]}
    </span>
  );
}

/** Marks a check after which later scans changed what the catalog holds about the bundle's files. */
export function NewerEvidence() {
  return (
    <span
      className="newer"
      title="A scan published after this check changed what the catalog holds about a file at one of the bundle's paths here: a file appeared or went, or its metadata or content evidence changed. The check may be out of date: check the bundle again."
    >
      changed since
    </span>
  );
}

/** A bundle's latest check at a base: state, when, and whether its files changed since. */
export function CheckState({ check }: { check: BundleCheck | null | undefined }) {
  return (
    <span className="check-state">
      <BundleStateBadge check={check} />
      {check && (
        <span className="small muted">
          {" "}
          by {check.operation === "verify" ? "Verify" : "Check"} <Ago ms={check.checked_at} />
        </span>
      )}
      {check?.newer_evidence && (
        <>
          {" "}
          <NewerEvidence />
        </>
      )}
      {check?.dismissed && (
        <>
          {" "}
          <span className="dismissed" title="A user dismissed this check: the bundle is not shown here while it is the latest check here">
            dismissed
          </span>
        </>
      )}
    </span>
  );
}
