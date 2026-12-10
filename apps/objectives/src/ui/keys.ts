import { useEffect } from "react";
import type { Store } from "../data/store";
import { type PickerKind, setUi, targets, ui } from "./app-state";
import { activeList } from "./list-registry";
import { openPicker } from "./picker";
import { navigate, setParam } from "./router";

const GO: Record<string, string> = { i: "/inbox", m: "/my", d: "/decisions", n: "/initiatives", p: "/projects", r: "/roadmap", v: "/views", s: "/settings" };
const PICK: Record<string, PickerKind> = { s: "state", p: "priority", o: "owner", a: "agent", l: "labels", d: "due", e: "estimate" };
const SHIFT_PICK: Record<string, PickerKind> = { P: "project", C: "cycle", M: "milestone" };

function typing(t: EventTarget | null): boolean {
  const el = t as HTMLElement | null;
  return !!el && (el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.tagName === "SELECT" || el.isContentEditable);
}

/** a control that Enter and Space already activate */
function control(t: EventTarget | null): boolean {
  return !!(t as HTMLElement | null)?.closest?.("button, a[href], summary, [role=button], [role=menuitem], [role=option][aria-selected]:not(.row)");
}

function overlay(): boolean {
  const s = ui();
  return s.palette.open || s.create.open || !!s.picker || s.help || !!s.chat;
}

/** Linear's keyboard map, on an scp look: one handler on the window, two-key `G` chords for navigation */
export function useKeys(store: Store): void {
  useEffect(() => {
    let chord: { key: string; at: number } | null = null;
    const onKey = (e: KeyboardEvent) => {
      const mod = e.metaKey || e.ctrlKey;
      if (mod && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setUi((s) => ({ palette: { open: !s.palette.open, mode: "root" } }));
        return;
      }
      if (e.key === "Escape" && overlay() && !e.defaultPrevented) {
        const s = ui();
        if (s.chat && !s.palette.open && !s.create.open && !s.picker && !s.help) setUi({ chat: null });
        else setUi({ palette: { open: false, mode: "root" }, create: { open: false }, picker: null, help: false });
        return;
      }
      if (e.defaultPrevented || typing(e.target) || overlay()) return;
      if (e.key === "Escape") {
        if (new URLSearchParams(location.search).has("peek")) setParam("peek", null);
        else if (ui().selection.length) setUi({ selection: [] });
        return;
      }
      if (mod || e.altKey) return;
      const list = activeList();
      const k = e.key;
      if (chord && Date.now() - chord.at < 1200 && chord.key === "g") {
        chord = null;
        const path = GO[k.toLowerCase()];
        if (path) {
          e.preventDefault();
          navigate(path);
        }
        return;
      }
      chord = null;
      if (k === "g") {
        chord = { key: "g", at: Date.now() };
        return;
      }
      if (k === "j" || k === "ArrowDown") {
        e.preventDefault();
        list?.move(1);
      } else if (k === "k" || k === "ArrowUp") {
        e.preventDefault();
        list?.move(-1);
      } else if (k === "x") list?.toggle();
      else if (k === "Enter" && !control(e.target)) list?.open();
      else if (k === " " && !control(e.target)) {
        e.preventDefault();
        list?.peek();
      } else if (k === "c") {
        e.preventDefault();
        setUi({ create: { open: true } });
      } else if (k === "?") setUi({ help: true });
      else if (k === "/") {
        e.preventDefault();
        setUi({ palette: { open: true, mode: "issues" } });
      } else if (k === "i" && targets().length) {
        void store.mutate({ op: "issue.update", ids: targets(), patch: { ownerId: store.index.ws.me } });
      } else if (SHIFT_PICK[k] && targets().length) {
        e.preventDefault();
        openPicker(SHIFT_PICK[k]!, targets());
      } else if (PICK[k] && targets().length) {
        e.preventDefault();
        openPicker(PICK[k]!, targets());
      } else if (k === "A" && list) {
        e.preventDefault();
        setUi({ selection: list.ids() });
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [store]);
}

export const SHORTCUTS: [string, string[]][] = [
  ["Command palette", ["⌘", "K"]],
  ["Create issue", ["C"]],
  ["Search", ["/"]],
  ["Move down / up", ["J", "K"]],
  ["Open issue", ["↵"]],
  ["Peek issue", ["Space"]],
  ["Select", ["X"]],
  ["Select all", ["⇧", "A"]],
  ["Status", ["S"]],
  ["Priority", ["P"]],
  ["Owner", ["O"]],
  ["Agent", ["A"]],
  ["Labels", ["L"]],
  ["Due date", ["D"]],
  ["Estimate", ["E"]],
  ["Assign to me", ["I"]],
  ["Move to project", ["⇧", "P"]],
  ["Move to cycle", ["⇧", "C"]],
  ["Go to inbox", ["G", "I"]],
  ["Go to my issues", ["G", "M"]],
  ["Go to decisions", ["G", "D"]],
  ["Go to roadmap", ["G", "R"]],
  ["Go to views", ["G", "V"]],
  ["Close / clear", ["Esc"]],
];
