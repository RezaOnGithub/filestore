import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import { adoptToken, api, onUnauthorized, takeTokenFromUrl } from "./api";
import type { Operation, ServerStatus, Target } from "./types";
import { loadFlag, plural, saveFlag } from "./util";

export type Tab = "browse" | "suggestions" | "scans" | "blobs" | "bundles" | "manifests" | "lineages" | "tags" | "history" | "settings";

export interface Nav {
  tab: Tab;
  /** Directory shown in Browse. */
  path: string;
  /** Selected entry (path) in Browse. */
  sel: string | null;
  blob: string | null;
  lineage: string | null;
  scan: number | null;
  tag: string | null;
  /** Selected bundle (its statement) in Bundles. */
  bundle: string | null;
  /** Selected manifest in Manifests. */
  manifest: string | null;
  /** A record of it to show, by ordinal. */
  record: number | null;
  /** A statement about it to show. */
  statement: string | null;
  /** In Manifests, the converters: "" for the list, or `name/version` for one. */
  converter: string | null;
}

const DEFAULT_NAV: Nav = {
  tab: "browse",
  path: "",
  sel: null,
  blob: null,
  lineage: null,
  scan: null,
  tag: null,
  bundle: null,
  manifest: null,
  record: null,
  statement: null,
  converter: null,
};

function readHash(): Nav {
  const p = new URLSearchParams(location.hash.slice(1));
  const nav = { ...DEFAULT_NAV };
  const tab = p.get("tab");
  if (tab) nav.tab = tab as Tab;
  nav.path = p.get("path") ?? "";
  nav.sel = p.get("sel");
  nav.blob = p.get("blob");
  nav.lineage = p.get("lineage");
  nav.tag = p.get("tag");
  nav.bundle = p.get("bundle");
  nav.manifest = p.get("manifest");
  nav.statement = p.get("statement");
  nav.converter = p.get("converter");
  const scan = p.get("scan");
  nav.scan = scan ? Number(scan) : null;
  const record = p.get("record");
  nav.record = record ? Number(record) : null;
  return nav;
}

function writeHash(nav: Nav) {
  const p = new URLSearchParams();
  p.set("tab", nav.tab);
  if (nav.path) p.set("path", nav.path);
  if (nav.sel != null) p.set("sel", nav.sel);
  if (nav.blob) p.set("blob", nav.blob);
  if (nav.lineage) p.set("lineage", nav.lineage);
  if (nav.tag) p.set("tag", nav.tag);
  if (nav.bundle) p.set("bundle", nav.bundle);
  if (nav.manifest) p.set("manifest", nav.manifest);
  if (nav.record != null) p.set("record", String(nav.record));
  if (nav.statement) p.set("statement", nav.statement);
  if (nav.converter != null) p.set("converter", nav.converter);
  if (nav.scan != null) p.set("scan", String(nav.scan));
  const h = `#${p.toString()}`;
  if (location.hash !== h) history.pushState(null, "", h);
}

/** Whether a Verify the UI starts also asks for thumbnails (localStorage). */
const WITH_THUMBNAILS = "filestore.verifyWithThumbnails";

export interface Toast {
  id: number;
  text: string;
  kind: "info" | "error";
}

/**
 * What views share, apart from the server's status and the running scan:
 * it changes only when one of these does, so that a view does not render
 * again on a status poll, or when a scan starts, if nothing it shows
 * changed.
 */
interface AppCtx {
  /** The server refused a request: this browser lacks the access token. */
  unauthorized: boolean;
  /**
   * `data_version` of the latest status taken while no scan held the
   * catalog (0 while the server cannot be reached): the data a view shows
   * can have changed when it changes.
   */
  version: number;
  nav: Nav;
  go(n: Partial<Nav>): void;
  toast(text: string, kind?: "info" | "error"): void;
  pollNow(): void;
  /**
   * Start a scan; a Verify also asks for thumbnails when `withThumbnails` is
   * set, unless it checks `bundle` at its one target, which never does.
   */
  runScan(operation: Operation, targets: Target[], bundle?: string): Promise<number | null>;
  withThumbnails: boolean;
  setWithThumbnails(on: boolean): void;
}

/**
 * The running scan and the latest publication, which change when a scan
 * starts or ends: only what shows them reads them.
 */
interface ScanCtx {
  /** A scan holds the catalog. */
  busy: boolean;
  /** The scan that holds it, if any. */
  busyScan: number | null;
  /** The latest publication. */
  publicationSeq: number;
}

/** The server's latest status, new on every poll, and the toasts. */
interface StatusCtx {
  status: ServerStatus | null;
  toasts: Toast[];
}

const Ctx = createContext<AppCtx | null>(null);
const ScanContext = createContext<ScanCtx | null>(null);
const StatusContext = createContext<StatusCtx | null>(null);

export function useApp(): AppCtx {
  const c = useContext(Ctx);
  if (!c) throw new Error("no app context");
  return c;
}

/** The running scan: a view that uses it renders again when a scan starts or ends. */
export function useScan(): ScanCtx {
  const c = useContext(ScanContext);
  if (!c) throw new Error("no scan context");
  return c;
}

/** The server's status: a view that uses it renders again on every poll. */
export function useStatus(): StatusCtx {
  const c = useContext(StatusContext);
  if (!c) throw new Error("no status context");
  return c;
}

export function AppProvider({ children }: { children: ReactNode }) {
  const [status, setStatus] = useState<ServerStatus | null>(null);
  const [unauthorized, setUnauthorized] = useState(false);
  const [nav, setNav] = useState<Nav>(readHash);
  const [toasts, setToasts] = useState<Toast[]>([]);
  const [withThumbnails, setThumbs] = useState(() => loadFlag(WITH_THUMBNAILS));
  const setWithThumbnails = useCallback((on: boolean) => {
    setThumbs(on);
    saveFlag(WITH_THUMBNAILS, on);
  }, []);
  const [version, setVersion] = useState(0);
  const timer = useRef<number | undefined>(undefined);
  const nextToast = useRef(1);
  // The running scan, for `runScan`'s message: read when called, so that
  // a scan's start changes nothing `runScan`'s users render.
  const running = useRef<number | null>(null);

  const toast = useCallback((text: string, kind: "info" | "error" = "info") => {
    const id = nextToast.current++;
    setToasts((t) => [...t, { id, text, kind }]);
    setTimeout(() => setToasts((t) => t.filter((x) => x.id !== id)), kind === "error" ? 9000 : 5000);
  }, []);

  const poll = useCallback(async () => {
    window.clearTimeout(timer.current);
    let busy = false;
    try {
      const s = await api.status();
      busy = !!s.busy;
      running.current = s.busy?.scan_id ?? null;
      setStatus(s);
      // During a scan the views keep what they loaded before it.
      if (!s.busy) setVersion(s.data_version);
      setUnauthorized(false);
    } catch {
      running.current = null;
      setStatus(null);
      setVersion(0);
    }
    timer.current = window.setTimeout(poll, busy ? 400 : 1500);
  }, []);

  useEffect(() => {
    onUnauthorized(() => setUnauthorized(true));
    poll();
    const onHash = () => {
      // The token URL opened in a tab that already shows the UI.
      const t = takeTokenFromUrl();
      if (t !== null)
        adoptToken(t).then((kept) => {
          if (kept) poll();
        });
      setNav(readHash());
    };
    window.addEventListener("popstate", onHash);
    return () => {
      window.clearTimeout(timer.current);
      window.removeEventListener("popstate", onHash);
    };
  }, [poll]);

  const go = useCallback((n: Partial<Nav>) => {
    setNav((cur) => {
      const next = { ...cur, ...n };
      writeHash(next);
      return next;
    });
  }, []);

  const runScan = useCallback(
    async (operation: Operation, targets: Target[], bundle?: string) => {
      if (targets.length === 0) return null;
      const thumbs = operation === "verify" && withThumbnails && !bundle;
      const what = bundle ? `bundle ${operation}` : thumbs ? `${operation} with thumbnails` : operation;
      const waiting = running.current != null ? ` (waits for scan #${running.current})` : "";
      toast(`Requesting ${what} of ${plural(targets.length, "target")}${waiting}…`);
      let id: number | null = null;
      try {
        const r = await api.submitScan(operation, targets, thumbs ? [{ name: "thumbnail" }] : undefined, bundle);
        id = r.id;
        toast(`Scan #${r.id} (${what}) queued`);
      } catch (e) {
        toast(`Could not queue the scan: ${(e as Error).message}`, "error");
      }
      poll();
      return id;
    },
    [toast, poll, withThumbnails],
  );

  const value: AppCtx = useMemo(
    () => ({
      unauthorized,
      version,
      nav,
      go,
      toast,
      pollNow: poll,
      runScan,
      withThumbnails,
      setWithThumbnails,
    }),
    [unauthorized, version, nav, go, toast, poll, runScan, withThumbnails, setWithThumbnails],
  );
  const busyScan = status?.busy?.scan_id ?? null;
  const publicationSeq = status?.info?.publication_seq ?? 0;
  const scanValue = useMemo(() => ({ busy: busyScan != null, busyScan, publicationSeq }), [busyScan, publicationSeq]);
  const statusValue = useMemo(() => ({ status, toasts }), [status, toasts]);
  return (
    <Ctx.Provider value={value}>
      <ScanContext.Provider value={scanValue}>
        <StatusContext.Provider value={statusValue}>{children}</StatusContext.Provider>
      </ScanContext.Provider>
    </Ctx.Provider>
  );
}

/**
 * Fetch data for a view, with `fn(signal)`, which passes `signal` to its
 * request: it is aborted when the inputs change or the view goes. `deps`
 * are the arguments of `fn`: the data
 * returned is always data fetched for the current `deps`, so while the
 * request for new arguments loads, `data` is undefined (and `loading`
 * set) rather than what was fetched for the previous ones, which a view
 * or a dialog would otherwise show, and submit, as if it were current.
 * The data is fetched again, and the previous data for the same
 * arguments kept meanwhile, when `refresh` changes, and, unless
 * `followData` is false, when catalog data changes (data_version) while
 * no scan holds the catalog; during a scan the last loaded data stays on
 * screen with its original age. With `followData` false, `refresh` must
 * say when the data can have changed.
 */
export function useApi<T>(fn: (signal: AbortSignal) => Promise<T>, deps: unknown[], followData = true, refresh: unknown = null) {
  // The data version as of the last status without a scan.
  const { version } = useApp();
  // The arguments, as a key that the data and the error are tagged with.
  const key = JSON.stringify(deps);
  const [state, setState] = useState<{ data?: T; key?: string; error: string | null; errorKey?: string; loading: boolean }>({
    error: null,
    loading: true,
  });
  const [tick, setTick] = useState(0);
  useEffect(() => {
    // A request whose inputs changed, or whose view is gone, is aborted:
    // waiting behind a scan, it would hold one of the browser's few
    // connections to the server until the scan ends.
    const ctl = new AbortController();
    setState((s) => ({ ...s, loading: true }));
    fn(ctl.signal).then(
      (data) => !ctl.signal.aborted && setState({ data, key, error: null, loading: false }),
      (e) => !ctl.signal.aborted && setState((s) => ({ ...s, error: String(e?.message ?? e), errorKey: key, loading: false })),
    );
    return () => ctl.abort();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, followData ? version : 0, tick, refresh]);
  const current = state.key === key;
  return {
    data: current ? state.data : undefined,
    error: state.errorKey === key ? state.error : null,
    loading: !current || state.loading,
    reload: () => setTick((t) => t + 1),
  };
}
