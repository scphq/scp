import { useSyncExternalStore } from "react";

export type Route =
  | { page: "inbox" }
  | { page: "my"; tab: "owned" | "agents" | "subscribed" }
  | { page: "decisions" }
  | { page: "issues"; space: string; layout: "list" | "board" }
  | { page: "projects"; space: string | null }
  | { page: "project"; key: string; tab: "overview" | "issues" | "updates" }
  | { page: "initiatives" }
  | { page: "initiative"; key: string }
  | { page: "cycles"; space: string }
  | { page: "roadmap" }
  | { page: "views" }
  | { page: "view"; id: string }
  | { page: "issue"; key: string }
  | { page: "settings"; tab: "states" | "labels" | "members"; space: string | null }
  | { page: "missing" };

let base = "";
const listeners = new Set<() => void>();

export function setBase(b: string): void {
  base = b.replace(/\/+$/, "");
}

export function href(path: string): string {
  return base + path;
}

export function parse(pathname: string): Route {
  const rel = pathname.startsWith(base) ? pathname.slice(base.length) : pathname;
  const [a, b, c, d] = rel.split("/").filter(Boolean).map(decodeURIComponent);
  switch (a) {
    case undefined:
    case "inbox":
      return { page: "inbox" };
    case "my":
      return { page: "my", tab: b === "agents" ? "agents" : b === "subscribed" ? "subscribed" : "owned" };
    case "decisions":
      return { page: "decisions" };
    case "s":
      if (!b) return { page: "missing" };
      if (c === "projects") return { page: "projects", space: b };
      if (c === "cycles") return { page: "cycles", space: b };
      return { page: "issues", space: b, layout: c === "board" ? "board" : "list" };
    case "projects":
      return { page: "projects", space: null };
    case "project":
      return b ? { page: "project", key: b, tab: c === "issues" ? "issues" : c === "updates" ? "updates" : "overview" } : { page: "missing" };
    case "initiatives":
      return b ? { page: "initiative", key: b } : { page: "initiatives" };
    case "roadmap":
      return { page: "roadmap" };
    case "views":
      return b ? { page: "view", id: b } : { page: "views" };
    case "issue":
      return b ? { page: "issue", key: b } : { page: "missing" };
    case "settings":
      return { page: "settings", tab: b === "labels" ? "labels" : b === "members" ? "members" : "states", space: c ?? null };
    default:
      void d;
      return { page: "missing" };
  }
}

function snapshot(): string {
  return location.pathname + location.search;
}

let lastPath = typeof location === "undefined" ? "" : location.pathname;
const pathListeners = new Set<() => void>();

/** runs before the new page renders, so it can reset what the old page targeted */
export function onPathChange(fn: () => void): void {
  pathListeners.add(fn);
}

function notify(): void {
  if (location.pathname !== lastPath) {
    lastPath = location.pathname;
    for (const l of pathListeners) l();
  }
  for (const l of listeners) l();
}

if (typeof window !== "undefined") window.addEventListener("popstate", notify);

export function navigate(path: string, opts: { replace?: boolean } = {}): void {
  const url = path.startsWith("?") ? location.pathname + path : href(path);
  if (url === snapshot()) return;
  if (opts.replace) history.replaceState(null, "", url);
  else history.pushState(null, "", url);
  notify();
}

/** sets or clears one query parameter, keeping the path */
export function setParam(name: string, value: string | null): void {
  const q = new URLSearchParams(location.search);
  if (value === null) q.delete(name);
  else q.set(name, value);
  const s = q.toString();
  history.replaceState(null, "", location.pathname + (s ? `?${s}` : ""));
  notify();
}

function subscribe(l: () => void): () => void {
  listeners.add(l);
  return () => listeners.delete(l);
}

export function useLocation(): { route: Route; params: URLSearchParams } {
  const s = useSyncExternalStore(subscribe, snapshot, snapshot);
  const at = s.indexOf("?");
  return { route: parse(at >= 0 ? s.slice(0, at) : s), params: new URLSearchParams(at >= 0 ? s.slice(at) : "") };
}

/** a plain left click on an in-app link navigates without a reload */
export function onLink(e: React.MouseEvent, path: string): void {
  if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
  e.preventDefault();
  navigate(path);
}
