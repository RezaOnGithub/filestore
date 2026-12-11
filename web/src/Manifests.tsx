// The Manifests tab (DESIGN.md §12.1, §12.2): every manifest, a manifest's
// records with the files linked to them and the statements that name it,
// and the registered converters with their scripts.

import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api } from "./api";
import { LinkFilesDialog, LinkRecordDialog, RegisterConverterDialog } from "./manifestDialogs";
import { useApi, useApp } from "./state";
import type { Manifest, RecordLink, RecordQuery, RecordView, Statement } from "./types";
import { byNameNewestFirst, displayPath, fmtBytes, plural, shortId } from "./util";
import { Ago, BlobLink, ErrorBox, JsonValue, LinkTarget, Loading, Modal, PathLink, PrettyJson, Rendering, StatementLink, usePending } from "./widgets";

export function Manifests() {
  const { nav, go } = useApp();
  const converters = nav.converter != null;
  return (
    <div className="split">
      <div className="split-main narrow">
        <div className="toolbar">
          <span className="segmented">
            <button className={converters ? "" : "on"} onClick={() => go({ converter: null })}>
              Manifests
            </button>
            <button className={converters ? "on" : ""} onClick={() => go({ converter: nav.converter ?? "" })}>
              Converters
            </button>
          </span>
        </div>
        {converters ? <ConverterList /> : <ManifestList />}
      </div>
      <aside className="split-side wide">
        {converters ? (
          nav.converter ? (
            <ConverterPanel key={nav.converter} which={nav.converter} />
          ) : (
            <div className="muted pad">Select a converter to read its script.</div>
          )
        ) : nav.manifest ? (
          <ManifestPanel key={nav.manifest} id={nav.manifest} />
        ) : (
          <div className="muted pad">Select a manifest.</div>
        )}
      </aside>
    </div>
  );
}

/** Where a manifest is: a current path of its file, or its Blob when no file holds it now. */
function ManifestPlace({ m }: { m: Manifest }) {
  if (m.paths.length === 0)
    return (
      <span title="No current file holds its content">
        <BlobLink id={m.blob} /> <span className="muted small">(no current file)</span>
      </span>
    );
  return (
    <span className="manifest-path" title={m.paths.map(displayPath).join("\n")}>
      {displayPath(m.paths[0])}
      {m.paths.length > 1 && <span className="muted"> +{m.paths.length - 1}</span>}
    </span>
  );
}

/** Manifests listed on a page. */
const LIST_PAGE = 500;

function ManifestList() {
  const { nav, go } = useApp();
  const [text, setText] = useState("");
  const [filter, setFilter] = useState("");
  const [offset, setOffset] = useState(0);
  // The server filters, so a manifest beyond the first page is found.
  const list = useApi((signal) => api.manifests(filter, offset, LIST_PAGE, signal), [filter, offset]);
  const p = list.data;
  return (
    <>
      <form
        className="toolbar"
        onSubmit={(e) => {
          e.preventDefault();
          setFilter(text.trim());
          setOffset(0);
        }}
      >
        <input placeholder="Path or rendering contains…" value={text} onChange={(e) => setText(e.target.value)} />
        <button type="submit">Filter</button>
        {filter && (
          <button
            type="button"
            className="link"
            onClick={() => {
              setText("");
              setFilter("");
              setOffset(0);
            }}
          >
            clear
          </button>
        )}
      </form>
      <p className="muted small">
        A manifest is a file whose content was rendered as JSON records: select a file in Browse and choose <i>Treat as manifest…</i>. The file stays as it is.
      </p>
      {!p ? (
        list.error ? <ErrorBox error={list.error} /> : <Loading what="manifests" />
      ) : (
        <>
          <div className="pager small">
            <span>
              {p.total === 0
                ? filter
                  ? "No manifest matches."
                  : "No manifests yet."
                : p.total <= p.limit && offset === 0
                  ? `${plural(p.total, filter ? "manifest matches" : "manifest", filter ? "manifests match" : "manifests")}, newest first`
                  : `${(offset + 1).toLocaleString()}–${Math.min(p.total, offset + p.manifests.length).toLocaleString()} of ${p.total.toLocaleString()}${filter ? " that match" : ""}, newest first`}
            </span>
            {p.total > p.limit && (
              <>
                <button disabled={offset === 0} onClick={() => setOffset(Math.max(0, offset - LIST_PAGE))}>
                  ‹ newer
                </button>
                <button disabled={offset + LIST_PAGE >= p.total} onClick={() => setOffset(offset + LIST_PAGE)}>
                  older ›
                </button>
              </>
            )}
          </div>
          <table className="entries">
            <thead>
              <tr>
                <th>File</th>
                <th>Rendered by</th>
                <th className="num">Records</th>
                <th>Made</th>
              </tr>
            </thead>
            <tbody>
              {p.manifests.map((m) => (
                <tr key={m.id} className={nav.manifest === m.id ? "sel" : ""} onClick={() => go({ manifest: m.id, record: null, statement: null })}>
                  <td className="name">
                    <ManifestPlace m={m} />
                  </td>
                  <td>
                    <Rendering m={m} />
                  </td>
                  <td className="num">{m.records.toLocaleString()}</td>
                  <td className="nowrap">
                    <Ago ms={m.created_at} />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </>
      )}
    </>
  );
}

/** Records on a page. */
const PAGE = 100;
/** Characters of a record shown on its line. */
const LINE = 240;

interface Filter {
  path: string;
  equals: string;
  contains: string;
}

const NO_FILTER: Filter = { path: "", equals: "", contains: "" };

function ManifestPanel({ id }: { id: string }) {
  const { nav } = useApp();
  const m = useApi((signal) => api.manifest(id, signal), [id]);
  const [dialog, setDialog] = useState<null | "link" | { record: number | null }>(null);
  // The records on screen: *Link files…* offers their keys without
  // fetching records again, which for a record of many megabytes costs.
  const [sample, setSample] = useState<RecordView[]>([]);
  const onLink = useCallback((record: number) => setDialog({ record }), []);
  if (!m.data) return m.error ? <ErrorBox error={m.error} /> : <Loading what="manifest" />;
  const d = m.data;
  return (
    <div className="detail">
      <h3>
        Manifest <span className="mono">{shortId(d.id)}</span>
      </h3>
      <div className="muted mono small">{d.id}</div>
      <table className="facts">
        <tbody>
          <tr>
            <th>File</th>
            <td>
              {d.paths.length ? (
                d.paths.map((p) => (
                  <div key={p}>
                    <PathLink path={p} />
                  </div>
                ))
              ) : (
                <span className="muted">no current file holds its content</span>
              )}
            </td>
          </tr>
          <tr>
            <th>Content</th>
            <td>
              <BlobLink id={d.blob} full />
            </td>
          </tr>
          <tr>
            <th>Rendered by</th>
            <td>
              <Rendering m={d} /> <span className="muted small">{d.converter ? "a registered converter: its script is a click away" : `built-in extractor, version ${d.version}`}</span>
            </td>
          </tr>
          {d.config !== "{}" && (
            <tr>
              <th>Configuration</th>
              <td className="mono small">{d.config}</td>
            </tr>
          )}
          <tr>
            <th>Records</th>
            <td>{d.records.toLocaleString()}</td>
          </tr>
          <tr>
            <th>Made</th>
            <td>
              <Ago ms={d.created_at} /> by scan #{d.scan}
            </td>
          </tr>
        </tbody>
      </table>
      <div className="toolbar">
        <button onClick={() => setDialog("link")} title="Link the files that the records name, by a path in each record, to those records; or every file below a directory to the manifest as a whole">
          Link files…
        </button>
        <button onClick={() => setDialog({ record: null })} title="Link one file to the manifest as a whole, by hand">
          Link a file…
        </button>
      </div>
      <Statements manifest={d} focus={nav.statement} />
      <Records m={d} focus={nav.record} onLink={onLink} onPage={setSample} />
      {dialog === "link" && <LinkFilesDialog m={d} sample={sample} onClose={() => setDialog(null)} />}
      {dialog && typeof dialog === "object" && <LinkRecordDialog m={d} record={dialog.record} onClose={() => setDialog(null)} />}
    </div>
  );
}

/** The statements that name a manifest, each with its lines on demand, and Withdraw. */
function Statements({ manifest, focus }: { manifest: Manifest; focus: string | null }) {
  const [history, setHistory] = useState(false);
  const list = useApi((signal) => api.statements(history, manifest.id, signal), [manifest.id, history]);
  const [open, setOpen] = useState<Set<string>>(() => new Set(focus ? [focus] : []));
  const [withdrawing, setWithdrawing] = useState<Statement | null>(null);
  // A statement asked for in the address shows its lines.
  useEffect(() => {
    if (focus) setOpen((o) => new Set([...o, focus]));
  }, [focus]);
  return (
    <div className="card">
      <div className="card-head">
        <b>Statements that name it</b>{" "}
        <label className="small muted">
          <input type="checkbox" checked={history} onChange={(e) => setHistory(e.target.checked)} /> withdrawn and superseded too
        </label>
      </div>
      {!list.data ? (
        list.error ? <ErrorBox error={list.error} /> : <Loading what="statements" />
      ) : list.data.length === 0 ? (
        <span className="muted">none: no file is linked to this manifest{history ? "" : " by a current statement"}</span>
      ) : (
        <ul className="plain links">
          {list.data.map((s) => (
            <li key={s.id} className={focus === s.id ? "focus" : ""}>
              <button
                className="link"
                onClick={() => {
                  const n = new Set(open);
                  if (n.has(s.id)) n.delete(s.id);
                  else n.add(s.id);
                  setOpen(n);
                }}
              >
                {open.has(s.id) ? "▾" : "▸"}
              </button>
              {s.bundle ? "bundle" : "statement"} <StatementLink id={s.id} bundle={s.bundle} manifest={manifest.id} />, {plural(s.links, "link")}
              {s.base != null && <span className="muted"> at {displayPath(s.base)}</span>}{" "}
              <span className="muted small" title={`configuration: ${s.submitter.configuration}`}>
                by {s.submitter.name} {s.submitter.version}, <Ago ms={s.created_at} />
              </span>
              {s.status !== "current" && <span className="dismissed"> {s.status}</span>}
              {s.status === "current" && (
                <button className="link small" onClick={() => setWithdrawing(s)} title="Its links stop counting; it stays in history">
                  withdraw…
                </button>
              )}
              {open.has(s.id) && <StatementLines id={s.id} />}
            </li>
          ))}
        </ul>
      )}
      {withdrawing && <WithdrawDialog s={withdrawing} onClose={() => setWithdrawing(null)} />}
    </div>
  );
}

/** Lines shown before "show all". */
const LINES = 200;

/** A statement's lines: each file's Blob, its bundle path, and the record, entry, and value it names. */
function StatementLines({ id }: { id: string }) {
  const st = useApi((signal) => api.statement(id, signal), [id]);
  const [all, setAll] = useState(false);
  if (!st.data) return st.error ? <ErrorBox error={st.error} /> : <Loading what="its lines" />;
  const lines = all ? st.data.lines : st.data.lines.slice(0, LINES);
  return (
    <div className="scroll-box">
      <table className="mini wide">
        <tbody>
          {lines.map((l) => (
            <tr key={l.ordinal}>
              <td className="num small muted">{l.ordinal + 2}</td>
              <td>
                <BlobLink id={l.blob} />
              </td>
              <td className="small">{l.path ?? ""}</td>
              <td className="small">
                <LinkTarget link={{ ...l, manifest: st.data!.manifest }} withManifest={false} />
                {l.role && <span className="muted"> ({l.role})</span>}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      {st.data.lines.length > lines.length && (
        <button className="link" onClick={() => setAll(true)}>
          show all {st.data.lines.length.toLocaleString()} lines
        </button>
      )}
    </div>
  );
}

function WithdrawDialog({ s, onClose }: { s: Statement; onClose(): void }) {
  const { toast, pollNow } = useApp();
  const { pending, run } = usePending();
  const withdraw = async () => {
    try {
      await api.withdrawStatement(s.id);
      toast(`Withdrew ${s.bundle ? "bundle" : "statement"} ${shortId(s.id)}; it stays in history`);
      pollNow();
      onClose();
    } catch (e) {
      toast((e as Error).message, "error");
    }
  };
  return (
    <Modal title={`Withdraw ${s.bundle ? "bundle" : "statement"} ${shortId(s.id)}?`} onClose={onClose}>
      <p>
        Its {plural(s.links, "link")} stop counting: files no longer show them{s.bundle ? ", and the bundle can no longer be checked" : ""}. Nothing in the tree changes, and the statement is not
        deleted: it stays in history.
      </p>
      <div className="modal-foot">
        <button onClick={onClose}>Cancel</button>
        <button className="primary" disabled={pending} onClick={() => run(withdraw)}>
          Withdraw
        </button>
      </div>
    </Modal>
  );
}

/** Files linked to a record or to the manifest: each link's files (or its Blob), with its entry, role, and statement. */
function Linked({ links, total, manifest }: { links: RecordLink[]; total: number; manifest: string }) {
  if (links.length === 0) return null;
  return (
    <ul className="plain linked">
      {links.map((l) => (
        <li key={`${l.statement}:${l.ordinal}`}>
          {l.paths.length ? (
            l.paths.map((p) => (
              <span key={p}>
                <PathLink path={p} />{" "}
              </span>
            ))
          ) : (
            <>
              <BlobLink id={l.blob} /> <span className="muted">(no current file)</span>{" "}
            </>
          )}
          {l.paths.length > 0 && <BlobLink id={l.blob} />}
          {l.entry && <span className="mono"> {l.entry}</span>}
          {l.role && <span className="muted"> ({l.role})</span>}
          <span className="muted small">
            {" "}
            by {l.bundle ? "bundle" : "statement"} <StatementLink id={l.statement} bundle={l.bundle} manifest={manifest} />
            {l.path ? ` as ${l.path}` : ""}
          </span>
        </li>
      ))}
      {total > links.length && <li className="muted small">… and {total - links.length} more</li>}
    </ul>
  );
}

/**
 * A manifest's records, a page at a time, each on one line with a click to
 * show it pretty-printed, the files linked to it, and *Link a file…*.
 * Filters are the API's: a JSON path that must exist, optionally equal to
 * a value, and a substring.
 */
function Records({ m, focus, onLink, onPage }: { m: Manifest; focus: number | null; onLink(record: number): void; onPage(records: RecordView[]): void }) {
  const [draft, setDraft] = useState<Filter>(NO_FILTER);
  const [filter, setFilter] = useState<Filter>(NO_FILTER);
  const [offset, setOffset] = useState(focus != null ? Math.floor(focus / PAGE) * PAGE : 0);
  const [open, setOpen] = useState<Set<number>>(() => new Set(focus != null ? [focus] : []));
  // A record asked for in the address: its page, unfiltered.
  useEffect(() => {
    if (focus == null) return;
    setDraft(NO_FILTER);
    setFilter(NO_FILTER);
    setOffset(Math.floor(focus / PAGE) * PAGE);
    setOpen((o) => new Set([...o, focus]));
  }, [focus]);
  const query: RecordQuery = {
    offset,
    limit: PAGE,
    path: filter.path || undefined,
    equals: filter.path && filter.equals ? filter.equals : undefined,
    contains: filter.contains || undefined,
  };
  // Records never change; their links do, with the catalog. The page is
  // fetched when it is another page, and on a catalog change only its
  // links, without the records, which can be many megabytes.
  const inputs = [m.id, offset, filter.path, filter.equals, filter.contains];
  const page = useApi((signal) => api.records(m.id, query, signal), inputs, false);
  const fresh = useApi((signal) => api.records(m.id, { ...query, data: false }, signal), inputs);
  const onToggle = useCallback(
    (ordinal: number) =>
      setOpen((o) => {
        const n = new Set(o);
        if (n.has(ordinal)) n.delete(ordinal);
        else n.add(ordinal);
        return n;
      }),
    [],
  );
  const apply = () => {
    setFilter({ ...draft, path: draft.path.trim() });
    setOffset(0);
  };
  // After a refused query, the page of the one before is not shown.
  const p = page.error ? undefined : page.data;
  // The links as last fetched, by record.
  const links = useMemo(() => new Map((fresh.data?.records ?? []).map((r) => [r.ordinal, r])), [fresh.data]);
  const filtered = !!(filter.path || filter.contains);
  useEffect(() => {
    if (p) onPage(p.records);
  }, [p, onPage]);
  return (
    <>
      {p && (fresh.data?.links_to_manifest_total ?? p.links_to_manifest_total) > 0 && (
        <div className="card">
          <div className="card-head">
            <b>Linked to the manifest as a whole</b> <span className="muted">({fresh.data?.links_to_manifest_total ?? p.links_to_manifest_total})</span>
          </div>
          <Linked links={fresh.data?.links_to_manifest ?? p.links_to_manifest} total={fresh.data?.links_to_manifest_total ?? p.links_to_manifest_total} manifest={m.id} />
        </div>
      )}
      <div className="card">
        <div className="card-head">
          <b>Records</b>{" "}
          {p && (
            <span className="muted">
              {filtered ? `${p.total.toLocaleString()} of ${m.records.toLocaleString()} match` : `${m.records.toLocaleString()}`}
            </span>
          )}
        </div>
        <form
          className="record-filter"
          onSubmit={(e) => {
            e.preventDefault();
            apply();
          }}
        >
          <input
            className="mono"
            placeholder="JSON path that must exist: $.name"
            value={draft.path}
            onChange={(e) => setDraft({ ...draft, path: e.target.value })}
            title="A SQLite JSON path, such as $.name, $.files[0].md5, or $.&quot;a key&quot;: only records where it names an element (a JSON null counts)"
          />
          <input
            className="mono"
            placeholder='equal to: "crab.mp4"'
            value={draft.equals}
            disabled={!draft.path.trim()}
            onChange={(e) => setDraft({ ...draft, equals: e.target.value })}
            title='A JSON value the element must equal, of the same JSON type: a string needs its quotes, "crab.mp4"'
          />
          <input placeholder="contains text…" value={draft.contains} onChange={(e) => setDraft({ ...draft, contains: e.target.value })} title="Text that the record's JSON must contain, case and all" />
          <button type="submit">Filter</button>
          {(filtered || draft !== NO_FILTER) && (
            <button
              type="button"
              className="link"
              onClick={() => {
                setDraft(NO_FILTER);
                setFilter(NO_FILTER);
                setOffset(0);
              }}
            >
              clear
            </button>
          )}
          {page.error && <span className="field-error">{page.error}</span>}
        </form>
        {!p ? (
          page.error ? null : <Loading what="records" />
        ) : (
          <>
            <Pager total={p.total} offset={offset} setOffset={setOffset} />
            <ol className="records">
              {p.records.map((r) => (
                <RecordRow
                  key={r.ordinal}
                  r={r}
                  linked={links.get(r.ordinal) ?? r}
                  open={open.has(r.ordinal)}
                  focus={focus === r.ordinal}
                  manifest={m.id}
                  onToggle={onToggle}
                  onLink={onLink}
                />
              ))}
            </ol>
            {p.records.length === 0 && <p className="muted">{filtered ? "No record matches." : "This manifest has no records."}</p>}
            {p.total > PAGE && <Pager total={p.total} offset={offset} setOffset={setOffset} />}
          </>
        )}
      </div>
    </>
  );
}

/**
 * One record on its line, or pretty-printed, with the files linked to it.
 * It renders again only when its record, its state, or its handlers
 * change: not on a status poll, nor when another record opens.
 */
const RecordRow = memo(function RecordRow({
  r,
  linked,
  open,
  focus,
  manifest,
  onToggle,
  onLink,
}: {
  r: RecordView;
  /** Its links, as last fetched. */
  linked: Pick<RecordView, "links" | "links_total">;
  open: boolean;
  focus: boolean;
  manifest: string;
  onToggle(ordinal: number): void;
  onLink(ordinal: number): void;
}) {
  const ref = useRef<HTMLLIElement>(null);
  // A record asked for in the address is scrolled to, once.
  useEffect(() => {
    if (focus) ref.current?.scrollIntoView({ block: "center" });
  }, [focus]);
  return (
    <li className={focus ? "focus" : ""} ref={ref}>
      <div className="record-line">
        <button className="link" title={open ? "Show it on one line" : "Show it pretty-printed"} onClick={() => onToggle(r.ordinal)}>
          {open ? "▾" : "▸"}
        </button>
        <span className="ordinal">{r.ordinal}</span>
        {open ? <span className="muted small">record {r.ordinal}</span> : <JsonValue value={r.data} limit={LINE} />}
        <button className="link small record-action" onClick={() => onLink(r.ordinal)} title="Link one file to this record, by hand">
          link a file…
        </button>
      </div>
      {open && <PrettyJson value={r.data} />}
      <Linked links={linked.links} total={linked.links_total} manifest={manifest} />
    </li>
  );
});

function Pager({ total, offset, setOffset }: { total: number; offset: number; setOffset(o: number): void }) {
  if (total <= PAGE) return null;
  const last = Math.floor((total - 1) / PAGE) * PAGE;
  return (
    <div className="pager small">
      <button disabled={offset === 0} onClick={() => setOffset(0)} title="First page">
        «
      </button>
      <button disabled={offset === 0} onClick={() => setOffset(Math.max(0, offset - PAGE))}>
        ‹ previous
      </button>
      <span>
        {(offset + 1).toLocaleString()}–{Math.min(total, offset + PAGE).toLocaleString()} of {total.toLocaleString()}
      </span>
      <button disabled={offset + PAGE >= total} onClick={() => setOffset(offset + PAGE)}>
        next ›
      </button>
      <button disabled={offset >= last} onClick={() => setOffset(last)} title="Last page">
        »
      </button>
    </div>
  );
}

// ----- converters -------------------------------------------------------------

function ConverterList() {
  const { nav, go } = useApp();
  const list = useApi((signal) => api.converters(signal), []);
  const [registering, setRegistering] = useState(false);
  return (
    <>
      <div className="toolbar">
        <button onClick={() => setRegistering(true)}>Register converter…</button>
      </div>
      <p className="muted small">
        A converter is a Python script that renders a file of another format as JSON records. Registering it stores its text under a name and version and runs nothing; a changed script is
        a new version.
      </p>
      {!list.data ? (
        list.error ? <ErrorBox error={list.error} /> : <Loading what="converters" />
      ) : (
        <table className="entries">
          <thead>
            <tr>
              <th>Converter</th>
              <th>Version</th>
              <th>Registered</th>
              <th className="num">Manifests</th>
            </tr>
          </thead>
          <tbody>
            {byNameNewestFirst(list.data).map((c) => {
              const key = `${c.name}/${c.version}`;
              return (
                <tr key={key} className={nav.converter === key ? "sel" : ""} onClick={() => go({ converter: key })}>
                  <td className="name mono">{c.name}</td>
                  <td className="mono">{c.version}</td>
                  <td className="nowrap">
                    <Ago ms={c.created_at} />
                  </td>
                  <td className="num">{c.manifests}</td>
                </tr>
              );
            })}
            {list.data.length === 0 && (
              <tr>
                <td colSpan={4} className="muted pad">
                  No converters yet. Register one to render files that are not JSON.
                </td>
              </tr>
            )}
          </tbody>
        </table>
      )}
      {registering && <RegisterConverterDialog onClose={() => setRegistering(false)} />}
    </>
  );
}

/** A converter and its script, read-only, with line numbers. */
function ConverterPanel({ which }: { which: string }) {
  const i = which.indexOf("/");
  const [name, version] = i < 0 ? [which, ""] : [which.slice(0, i), which.slice(i + 1)];
  const c = useApi((signal) => api.converter(name, version, signal), [name, version]);
  if (!c.data) return c.error ? <ErrorBox error={c.error} /> : <Loading what="converter" />;
  const d = c.data;
  const lines = d.script.split("\n");
  if (lines.length > 1 && lines[lines.length - 1] === "") lines.pop();
  return (
    <div className="detail">
      <h3>
        Converter <span className="mono">{d.name}</span> version <span className="mono">{d.version}</span>
      </h3>
      <p>
        Registered <Ago ms={d.created_at} /> ({d.op}); {fmtBytes(d.bytes)}, {plural(lines.length, "line")}. It has rendered {plural(d.manifests, "manifest")}. Filestore runs this stored text,
        which never changes: a changed script is registered as a new version.
      </p>
      <pre className="source">
        {lines.map((l, n) => (
          <span key={n} className="source-line">
            {l}
            {"\n"}
          </span>
        ))}
      </pre>
    </div>
  );
}
