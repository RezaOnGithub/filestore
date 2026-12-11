import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import { useApp, useScan } from "./state";
import type { Assignment, BundleCheck, Link, Manifest, Status } from "./types";
import { BUNDLE_STATE_HELP, BUNDLE_STATE_LABEL, STATUS_HELP, STATUS_LABEL, ago, displayPath, fmtBytes, fmtTime, jsonTextUpTo, parentPath, shortId } from "./util";

export function Badge({ status, issue }: { status: Status; issue?: boolean }) {
  return (
    <span className={`badge st-${status}`} title={STATUS_HELP[status]}>
      {STATUS_LABEL[status] ?? status}
      {issue && <span className="badge-issue" title="The last attempt failed; this is last-known evidence">!</span>}
    </span>
  );
}

/** What `Ago`s listen to: one timer for all of them, every 30 s. */
const tickers = new Set<() => void>();
let ticker: number | undefined;

function onTick(f: () => void): () => void {
  tickers.add(f);
  if (ticker === undefined) ticker = window.setInterval(() => tickers.forEach((t) => t()), 30_000);
  return () => {
    tickers.delete(f);
    if (tickers.size === 0) {
      window.clearInterval(ticker);
      ticker = undefined;
    }
  };
}

/**
 * Relative time that stays current; the absolute time is in the tooltip.
 * A table of thousands of rows has as many: they share one timer, and one
 * renders again on its tick only when its text changes. A render for
 * another reason, such as the busy bar's on every poll, shows the time
 * as of that render.
 */
export function Ago({ ms }: { ms: number | null | undefined }) {
  const [, setText] = useState(() => ago(ms));
  useEffect(() => onTick(() => setText(ago(ms))), [ms]);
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

/**
 * One submission at a time: `run(f)` does nothing while an earlier one is
 * pending, and `pending` disables the button that submits, so a double
 * click submits once.
 */
export function usePending(): { pending: boolean; run(f: () => Promise<unknown>): Promise<void> } {
  const [pending, setPending] = useState(false);
  const busy = useRef(false);
  const run = useCallback(async (f: () => Promise<unknown>) => {
    if (busy.current) return;
    busy.current = true;
    setPending(true);
    try {
      await f();
    } finally {
      busy.current = false;
      setPending(false);
    }
  }, []);
  return { pending, run };
}

export function ErrorBox({ error }: { error: string | null | undefined }) {
  if (!error) return null;
  return <div className="error-box">{error}</div>;
}

export function Loading({ what }: { what?: string }) {
  const { busyScan } = useScan();
  return (
    <div className="muted pad">
      {busyScan != null
        ? `Waiting for scan #${busyScan} to release the catalog${what ? ` (${what})` : ""}…`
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

/**
 * A statement, by the short form of its ID. A bundle opens in Bundles; a
 * statement that is no bundle, given its manifest, opens with that
 * manifest in Manifests, and otherwise in the Bundles panel too.
 */
export function StatementLink({ id, bundle, manifest }: { id: string; bundle?: boolean; manifest?: string | null }) {
  const { go } = useApp();
  return (
    <a
      className="mono blob-link"
      href="#"
      title={id}
      onClick={(e) => {
        e.preventDefault();
        e.stopPropagation();
        if (bundle === false && manifest) go({ tab: "manifests", manifest, statement: id, record: null, converter: null });
        else go({ tab: "bundles", bundle: id });
      }}
    >
      {shortId(id)}
    </a>
  );
}

/** A manifest, by the short form of its ID; opens it in Manifests, at a record if one is given. */
export function ManifestLink({ id, record, children }: { id: string; record?: number | null; children?: ReactNode }) {
  const { go } = useApp();
  return (
    <a
      className={children ? "" : "mono blob-link"}
      href="#"
      title={record != null ? `${id}, record ${record}` : id}
      onClick={(e) => {
        e.preventDefault();
        e.stopPropagation();
        go({ tab: "manifests", manifest: id, record: record ?? null, statement: null, converter: null });
      }}
    >
      {children ?? shortId(id)}
    </a>
  );
}

/** A registered converter, by name and version; opens its source in Manifests. */
export function ConverterLink({ name, version }: { name: string; version: string }) {
  const { go } = useApp();
  return (
    <a
      href="#"
      className="converter-name"
      title={`Converter ${name} version ${version}: show its script`}
      onClick={(e) => {
        e.preventDefault();
        e.stopPropagation();
        go({ tab: "manifests", converter: `${name}/${version}` });
      }}
    >
      ⚙ {name} {version}
    </a>
  );
}

/** How a manifest was rendered: a built-in extractor, or a converter (visibly, with a link to its script). */
export function Rendering({ m }: { m: Manifest }) {
  return (
    <span className="rendering">
      {m.converter ? <ConverterLink name={m.converter.name} version={m.converter.version} /> : <span className="mono" title={`built-in extractor ${m.name}, version ${m.version}`}>{m.name}</span>}
      {m.config !== "{}" && (
        <span className="mono small muted" title="its configuration">
          {" "}
          {m.config}
        </span>
      )}
    </span>
  );
}

/**
 * A JSON value compactly on one line, cut at `limit` characters; a click
 * shows it pretty-printed. The text is written once per value, and only
 * as far as it is shown.
 */
export const JsonValue = memo(function JsonValue({ value, limit = 160 }: { value: unknown; limit?: number }) {
  const [open, setOpen] = useState(false);
  const line = useMemo(() => jsonTextUpTo(value, 0, limit), [value, limit]);
  if (open)
    return (
      <span className="json-value open">
        <button className="link" onClick={() => setOpen(false)} title="Show it on one line">
          ▾
        </button>
        <PrettyJson value={value} />
      </span>
    );
  return (
    <span className={line.cut || /[[{]/.test(line.text[0] ?? "") ? "json-value mono clickable" : "json-value mono"} onClick={() => setOpen(true)} title="Show it pretty-printed">
      {line.cut ? `${line.text}…` : line.text}
    </span>
  );
});

/** Pretty-printed JSON text shown at most. */
const PRETTY_LIMIT = 256 * 1024;

/** A JSON value pretty-printed, in monospace; written once per value, and cut beyond `PRETTY_LIMIT` characters. */
export const PrettyJson = memo(function PrettyJson({ value }: { value: unknown }) {
  const pretty = useMemo(() => jsonTextUpTo(value, 2, PRETTY_LIMIT), [value]);
  return (
    <>
      <pre className="json">{pretty.cut ? `${pretty.text}\n…` : pretty.text}</pre>
      {pretty.cut && <div className="muted small">Only the first {fmtBytes(PRETTY_LIMIT)} of its text are shown.</div>}
    </>
  );
});

/**
 * What a link names in its manifest: the manifest, record, and entry, and
 * the JSON value the link carries, with a link to the record.
 */
export function LinkTarget({
  link,
  withManifest = true,
  limit,
}: {
  link: Pick<Link, "manifest" | "record" | "entry" | "value" | "value_omitted">;
  withManifest?: boolean;
  /** Characters of the value shown on one line. */
  limit?: number;
}) {
  if (!link.manifest) return null;
  const record = link.record ?? (link.entry != null ? 0 : null);
  return (
    <span className="link-target">
      {withManifest && <ManifestLink id={link.manifest} />}
      {record == null ? (
        <span className="muted"> {withManifest ? "as a whole" : "the manifest as a whole"}</span>
      ) : (
        <>
          {" "}
          <ManifestLink id={link.manifest} record={record}>
            record {record}
          </ManifestLink>
          {link.entry != null && <span className="mono"> {link.entry}</span>}
          {link.value_omitted ? (
            <span className="muted"> = (not inlined: too large, or past this view's limit; see the record)</span>
          ) : (
            <>
              {" "}
              = <JsonValue value={link.value} limit={limit} />
            </>
          )}
        </>
      )}
    </span>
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
