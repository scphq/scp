import { createRoot } from "react-dom/client";
import { App } from "./app";
import { httpTransport } from "./data/http-transport";
import { createRpcSource } from "./data/rpc-source";
import { Store } from "./data/store";
import { applyTheme, savedTheme } from "./ui/app-state";
import { setClock } from "./ui/kit";
import { setBase } from "./ui/router";

/**
 * the shell configures the app on <html> (no inline script, so the CSP stays strict):
 * - data-base: the app's mount path ("auto": /orgs/<handle>/objectives);
 * - data-api: where the SPEC 1.2 routes live, "" for this origin, or another implementation;
 * - data-events: the events stream URL ("auto": /orgs/<handle>/events);
 * - data-csrf or data-session: the CSRF token, or a route that answers it;
 * - data-org: the org, for a host that serves many; data-sign-in: where a signed-out browser goes;
 * - data-config: a URL answering {api, events, token, org, csrf, session, signIn}, for a host that
 *   hands out a bearer credential instead of a cookie session;
 * - data-source="mock": the in-memory server, for development and screenshots.
 */
const cfg = document.documentElement.dataset;
const q = new URLSearchParams(location.search);
const mounted = /^(\/orgs\/[^/]+)\/objectives(\/|$)/.exec(location.pathname);
const base = cfg.base === "auto" ? (mounted ? `${mounted[1]}/objectives` : "") : (cfg.base ?? "");
setBase(base);
const mock = cfg.source === "mock";
const theme = q.get("theme");
applyTheme(theme === "light" || theme === "dark" ? theme : savedTheme());

interface Config {
  api?: string;
  events?: string;
  token?: string;
  org?: string;
  csrf?: string;
  session?: string;
  signIn?: string;
}

async function config(): Promise<Config> {
  const own: Config = {
    ...(cfg.api ? { api: cfg.api } : {}),
    ...(cfg.events ? { events: cfg.events === "auto" ? (mounted ? `${mounted[1]}/events` : "") : cfg.events } : {}),
    ...(cfg.org ? { org: cfg.org } : {}),
    ...(cfg.csrf ? { csrf: cfg.csrf } : {}),
    ...(cfg.session ? { session: cfg.session } : {}),
    ...(cfg.signIn ? { signIn: cfg.signIn } : {}),
  };
  if (!cfg.config) return own;
  const res = await fetch(cfg.config, { credentials: "same-origin", cache: "no-store", headers: { accept: "application/json" } });
  return { ...own, ...((await res.json()) as Config) };
}

async function transport() {
  if (!mock) {
    const c = await config();
    return httpTransport({
      ...(c.api ? { base: c.api } : {}),
      ...(c.events ? { events: c.events } : {}),
      ...(c.token ? { token: c.token } : {}),
      ...(c.org ? { org: c.org } : {}),
      ...(c.csrf ? { csrf: c.csrf } : {}),
      ...(c.session ? { session: c.session } : {}),
      ...(c.signIn ? { signIn: c.signIn } : {}),
    });
  }
  const { MockServer } = await import("./data/mock-server");
  const server = new MockServer({ issues: Number(q.get("issues") ?? 0), live: q.has("live"), latency: Number(q.get("latency") ?? 0) });
  setClock(() => server.time);
  return server;
}
const store = new Store(createRpcSource(await transport()));

const root = document.getElementById("root") ?? document.body.appendChild(document.createElement("div"));
createRoot(root).render(<App store={store} />);
