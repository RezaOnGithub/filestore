// Thumbnails: artifacts fetched with the access token and shown from
// object URLs.
//
// The API needs the bearer token, which an <img src> cannot send, so each
// image is fetched through the API client. An artifact never changes under
// its name, so one object URL per artifact serves every image that shows
// it; the URL is revoked shortly after the last of them is gone. A missing
// file (404, until a thumbnail Verify makes it again) shows nothing.
//
// At most a few are fetched at a time, and none is started while a scan
// holds the catalog: the artifact route waits for the worker like every
// view, and waiting requests would take up the connections the browser
// keeps for this server, which the status poll needs.

import { useEffect, useReducer, useRef, useState } from "react";
import type { RefObject } from "react";
import { api } from "./api";
import { useApp, useScan } from "./state";

interface Slot {
  blob: string;
  name: string;
  state: "queued" | "loading" | "ready" | "missing";
  url: string | null;
  /** Re-render functions of the components that show it. */
  users: Set<() => void>;
  /** Timer that forgets the slot once nobody shows it. */
  linger?: number;
}

const PARALLEL = 3;
const LINGER_MS = 5000;
const slots = new Map<string, Slot>();
const queue: Slot[] = [];
let loading = 0;
let paused = false;

const keyOf = (blob: string, name: string) => `${blob}/${name}`;

function pump() {
  while (!paused && loading < PARALLEL && queue.length > 0) {
    const s = queue.shift()!;
    if (s.state === "queued" && slots.get(keyOf(s.blob, s.name)) === s) load(s);
  }
}

async function load(s: Slot) {
  loading++;
  s.state = "loading";
  try {
    const bytes = await api.artifact(s.blob, s.name);
    if (slots.get(keyOf(s.blob, s.name)) === s) {
      s.url = URL.createObjectURL(bytes);
      s.state = "ready";
    }
  } catch {
    // Not found, or not loadable: show nothing, quietly.
    s.state = "missing";
  } finally {
    loading--;
    s.users.forEach((f) => f());
    pump();
  }
}

function acquire(blob: string, name: string, user: () => void): Slot {
  const key = keyOf(blob, name);
  let s = slots.get(key);
  if (!s) {
    s = { blob, name, state: "queued", url: null, users: new Set() };
    slots.set(key, s);
    queue.push(s);
  }
  window.clearTimeout(s.linger);
  s.users.add(user);
  pump();
  return s;
}

function release(s: Slot, user: () => void) {
  s.users.delete(user);
  if (s.users.size > 0) return;
  s.linger = window.setTimeout(() => {
    if (s.users.size > 0) return;
    slots.delete(keyOf(s.blob, s.name));
    if (s.url) URL.revokeObjectURL(s.url);
  }, LINGER_MS);
}

/** Try a missing artifact again: a thumbnail Verify may have made it. */
function retry(s: Slot) {
  if (s.state !== "missing") return;
  s.state = "queued";
  queue.push(s);
  pump();
}

/**
 * The object URL of artifact `name` of Blob `blob`, once loaded; null
 * before, without one, or if it cannot be loaded.
 */
export function useArtifact(blob: string | null | undefined, name: string | null | undefined): string | null {
  const { version } = useApp();
  const { busy } = useScan();
  const [, render] = useReducer((n: number) => n + 1, 0);
  const key = blob && name ? keyOf(blob, name) : null;
  useEffect(() => {
    paused = busy;
    pump();
  }, [busy]);
  useEffect(() => {
    if (!blob || !name) return;
    const s = acquire(blob, name, render);
    return () => release(s, render);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);
  useEffect(() => {
    const s = key ? slots.get(key) : undefined;
    if (s) retry(s);
  }, [key, version]);
  return key ? (slots.get(key)?.url ?? null) : null;
}

/** An artifact image, or nothing until it has loaded. */
export function ArtifactImage({ blob, name, className, title }: { blob: string | null | undefined; name: string | null | undefined; className?: string; title?: string }) {
  const url = useArtifact(blob, name);
  if (!url) return null;
  return <img className={className} src={url} alt="" title={title} />;
}

let observer: IntersectionObserver | null = null;
const watched = new Map<Element, (visible: boolean) => void>();

/** Whether the element is (at least partly) on screen, scroll containers included. */
export function useVisible(ref: RefObject<Element | null>): boolean {
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    observer ??= new IntersectionObserver((entries) => {
      for (const e of entries) watched.get(e.target)?.(e.isIntersecting);
    });
    watched.set(el, setVisible);
    observer.observe(el);
    return () => {
      watched.delete(el);
      observer?.unobserve(el);
    };
  }, [ref]);
  return visible;
}

/** An artifact image that loads only while its box is on screen. */
export function LazyArtifactImage({ blob, name, className, title }: { blob: string | null | undefined; name: string | null | undefined; className?: string; title?: string }) {
  const box = useRef<HTMLSpanElement>(null);
  const visible = useVisible(box);
  return (
    <span ref={box} className={className}>
      <ArtifactImage blob={visible ? blob : null} name={visible ? name : null} title={title} />
    </span>
  );
}
