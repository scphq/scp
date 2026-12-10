import { useSyncExternalStore } from "react";
import type { Id } from "../data/types";

export type PickerKind = "state" | "priority" | "owner" | "agent" | "labels" | "due" | "estimate" | "project" | "cycle" | "milestone" | "relation" | "parent";

export interface PickerRequest {
  kind: PickerKind;
  ids: Id[];
  /** where to open; a keyboard open has none and centres like the palette */
  anchor?: { x: number; y: number; w: number; h: number };
  /** for a relation pick, which kind to add */
  relation?: "blocks" | "blocked by" | "related" | "duplicate";
}

export interface UiState {
  palette: { open: boolean; mode: "root" | "issues" | "actions" };
  create: { open: boolean; spaceId?: Id; parentId?: Id; projectId?: Id; stateId?: Id };
  picker: PickerRequest | null;
  help: boolean;
  toast: { text: string; key: number } | null;
  /** the issue the list cursor is on, so shortcuts know their target */
  focus: Id | null;
  selection: Id[];
  theme: "system" | "light" | "dark";
  /** the side chat open in the drawer */
  chat: { issueId: Id; chatId: Id } | null;
}

let state: UiState = {
  palette: { open: false, mode: "root" },
  create: { open: false },
  picker: null,
  help: false,
  toast: null,
  focus: null,
  selection: [],
  theme: "system",
  chat: null,
};
const listeners = new Set<() => void>();

export function ui(): UiState {
  return state;
}

export function setUi(patch: Partial<UiState> | ((s: UiState) => Partial<UiState>)): void {
  state = { ...state, ...(typeof patch === "function" ? patch(state) : patch) };
  for (const l of listeners) l();
}

export function useUi<T>(select: (s: UiState) => T): T {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => select(state),
    () => select(state),
  );
}

let toastTimer: ReturnType<typeof setTimeout> | undefined;
export function toast(text: string): void {
  clearTimeout(toastTimer);
  setUi({ toast: { text, key: Date.now() } });
  toastTimer = setTimeout(() => setUi({ toast: null }), 2600);
}

/** what a shortcut acts on: the selection, else the focused issue */
export function targets(): Id[] {
  return state.selection.length ? state.selection : state.focus ? [state.focus] : [];
}

export function applyTheme(theme: UiState["theme"]): void {
  if (theme === "system") delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = theme;
  try {
    localStorage.setItem("scp.obj.theme", theme);
  } catch {}
  setUi({ theme });
}

export function savedTheme(): UiState["theme"] {
  try {
    const t = localStorage.getItem("scp.obj.theme");
    return t === "light" || t === "dark" ? t : "system";
  } catch {
    return "system";
  }
}
