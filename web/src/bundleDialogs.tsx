// Dialogs for bundles (DESIGN.md §12.3): checking a bundle at a directory
// of the user's choice.

import { useState } from "react";
import { api } from "./api";
import { useApi, useApp } from "./state";
import type { TreeNode } from "./types";
import { displayPath } from "./util";
import { Modal } from "./widgets";

/** A directory tree to pick one directory from: current directories only. */
function PickerNode({ node, depth, picked, onPick }: { node: { name: string; path: string; has_subdirs: boolean }; depth: number; picked: string | null; onPick(p: string): void }) {
  const [open, setOpen] = useState(depth === 0);
  const children = useApi(() => (open ? api.tree(node.path) : Promise.resolve([] as TreeNode[])), [open, node.path]);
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

/**
 * Check or Verify bundle `bundle` at a directory the user picks: how a
 * bundle that moved is checked where it is now.
 */
export function CheckAtDialog({ bundle, label, onClose }: { bundle: string; label: string; onClose(): void }) {
  const { runScan } = useApp();
  const [picked, setPicked] = useState<string | null>(null);
  const [operation, setOperation] = useState<"check" | "verify">("check");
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
      <div className="picker-tree">
        <PickerNode node={{ name: "/", path: "", has_subdirs: true }} depth={0} picked={picked} onPick={setPicked} />
      </div>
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
        <button className="primary" disabled={picked == null} onClick={run}>
          {operation === "check" ? "Check" : "Verify"} the bundle here
        </button>
      </div>
    </Modal>
  );
}
