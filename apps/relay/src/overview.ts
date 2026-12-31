import { type ActivityRow, type EndpointView, GONE_PREFIX, shownTitle, type TopicBoardRow } from "@scp-dev/core";
import type { MachineRow } from "@scp-dev/hub";
import type { Overview } from "./hub/routes";
import { Html, html } from "./html";
import { notice } from "./orgs";
import { harnessIcon, ICON_PATHS } from "./harness-icons";

export { harnessIcon, ICON_PATHS };

/** how often the page refetches itself, in ms */
export const REFRESH_MS = 8000;

export function ago(at: string | null, now: number): string {
  if (!at) return "never";
  const s = Math.max(0, Math.round((now - Date.parse(at)) / 1000));
  if (s < 5) return "just now";
  if (s < 60) return `${s}s ago`;
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86_400) return `${Math.floor(s / 3600)}h ago`;
  return `${Math.floor(s / 86_400)}d ago`;
}

/** `acme/laptop/lead` as its machine and handle */
export function splitAddress(address: string): { machine: string; handle: string } {
  const [, machine = "", ...rest] = address.split("/");
  return { machine, handle: rest.join("/") || machine };
}

interface MachineGroup {
  name: string;
  machine: MachineRow | null;
  endpoints: EndpointView[];
  /** its agents listed under a parent on another machine */
  away: number;
}

/** each agent under its machine; with `nest`, under the machine of its topmost listed ancestor, so a session linked under a parent on another machine nests there */
export function groupByMachine(o: Overview, nest = false): MachineGroup[] {
  const groups = new Map<string, MachineGroup>(o.machines.map((m) => [m.name, { name: m.name, machine: m, endpoints: [], away: 0 }]));
  const group = (name: string): MachineGroup => {
    let g = groups.get(name);
    if (!g) {
      g = { name, machine: null, endpoints: [], away: 0 };
      groups.set(name, g);
    }
    return g;
  };
  const agents = new Map(o.endpoints.filter((e) => e.kind === "agent").map((e) => [e.address, e]));
  for (const e of agents.values()) {
    let top = e;
    const seen = new Set([e.address]);
    for (let up = nest ? agents.get(top.parent ?? "") : undefined; up && !seen.has(up.address); up = agents.get(up.parent ?? "")) {
      seen.add(up.address);
      top = up;
    }
    const own = splitAddress(e.address).machine;
    const host = nest ? splitAddress(top.address).machine : own;
    group(host).endpoints.push(e);
    if (host !== own) group(own).away++;
  }
  return [...groups.values()];
}

/** how an idle agent gets woken by a message; absent or `none` means it reads at its next turn */
export const wakeOf = (e: EndpointView): string | null => (e.wake && e.wake !== "none" ? e.wake : null);

const BOLT = html`<svg class="bolt" viewBox="0 0 16 16" aria-hidden="true"><path d="M9.5 1 3 9h4.5L6.5 15 13 7H8.5z" fill="currentColor"/></svg>`;

/** how a message wakes an agent, in words: a hibernated one's wake hook, a spawn that holds its finished worker, else the mechanism */
export function wakeHow(wake: string): string {
  if (wake.startsWith("hook:")) return `a message runs its ${wake.slice(5)} wake hook`;
  if (wake === "spawn-resume") return "a message resumes it through its spawn";
  return `a message wakes it via ${wake}`;
}

function presence(e: EndpointView): { cell: Html; tip: string } {
  const wake = wakeOf(e);
  const tip = e.waking
    ? "hibernated, its machine is waking"
    : wake
      ? `${e.presence}, ${wakeHow(wake)}`
      : e.presence === "idle"
        ? "idle, reads messages at its next turn"
        : e.presence;
  return {
    cell: html`<span class="dot ${e.presence}${wake ? " wake" : ""}" aria-hidden="true"></span><span class="mini">${e.waking ? "waking" : e.presence}</span>${wake ? html` <span class="wake-badge">${BOLT}<span class="sr">${wakeHow(wake)}</span></span>` : ""}`,
    tip,
  };
}

/** sized in markup too, so a stale or missing stylesheet never blows it up */
export const hicon = (harness: string | null): Html => {
  const key = harnessIcon(harness);
  return html`<svg class="hicon h-${key}" width="12" height="12" viewBox="0 0 24 24" role="img" aria-label="${harness ?? "unknown harness"}">${new Html(ICON_PATHS[key]!)}</svg>`;
};

const CARET = html`<svg width="8" height="8" viewBox="0 0 8 8" aria-hidden="true"><path d="M2 .75 6.5 4 2 7.25z" fill="currentColor"/></svg>`;

/** a handle as people read it: a retired row's `_gone_<id>` shows as ended */
export const shown = (handle: string): string => (handle.startsWith(GONE_PREFIX) ? "(ended)" : handle);

export const handleOf = (address: string): string => shown(splitAddress(address).handle);

/** labels worth a chip: the machine label repeats the section header */
export const chips = (l: Record<string, string>): [string, string][] => Object.entries(l).filter(([k]) => k !== "machine");

const RANK: Record<string, number> = { online: 0, idle: 1, hibernated: 1, offline: 2 };

const byPresence = (a: EndpointView, b: EndpointView): number =>
  (RANK[a.presence] ?? 3) - (RANK[b.presence] ?? 3) || splitAddress(a.address).handle.localeCompare(splitAddress(b.address).handle);

export interface Row {
  e: EndpointView;
  /** nesting under a parent shown in the rows above, 0 for a root */
  depth: number;
  /** the addresses of its listed ancestors, root first */
  anc: string[];
  /** how many rows sit directly under it */
  kids: number;
}

/** online, then idle, then offline, then by handle, each subagent right under its parent when the parent is listed */
export function orderRows(endpoints: EndpointView[]): Row[] {
  const listed = new Set(endpoints.map((e) => e.address));
  const kids = new Map<string, EndpointView[]>();
  const roots: EndpointView[] = [];
  for (const e of endpoints) {
    if (e.parent && e.parent !== e.address && listed.has(e.parent)) kids.set(e.parent, [...(kids.get(e.parent) ?? []), e]);
    else roots.push(e);
  }
  const out: Row[] = [];
  const seen = new Set<string>();
  const walk = (list: EndpointView[], anc: string[]): void => {
    for (const e of list.sort(byPresence)) {
      if (seen.has(e.address)) continue;
      seen.add(e.address);
      out.push({ e, depth: anc.length, anc, kids: 0 });
      walk(kids.get(e.address) ?? [], [...anc, e.address]);
    }
  };
  walk(roots, []);
  walk(
    endpoints.filter((e) => !seen.has(e.address)),
    [],
  );
  const byAddress = new Map(out.map((r) => [r.e.address, r]));
  for (const r of out) if (r.anc.length) byAddress.get(r.anc.at(-1)!)!.kids++;
  return out;
}

export interface Tree {
  root: EndpointView;
  /** its live descendants via parent, online first */
  kids: EndpointView[];
}

const live = (e: EndpointView): boolean => e.presence !== "offline";

/** each orchestrator (an agent with no listed parent) with its live descendants, biggest first; all-offline trees drop out */
export function fleetTrees(endpoints: EndpointView[]): Tree[] {
  const agents = endpoints.filter((e) => e.kind === "agent");
  const listed = new Set(agents.map((e) => e.address));
  const under = new Map<string, EndpointView[]>();
  const roots: EndpointView[] = [];
  for (const e of agents) {
    if (e.parent && e.parent !== e.address && listed.has(e.parent)) under.set(e.parent, [...(under.get(e.parent) ?? []), e]);
    else roots.push(e);
  }
  const seen = new Set<string>();
  const grow = (root: EndpointView): Tree => {
    seen.add(root.address);
    const kids: EndpointView[] = [];
    const stack = [...(under.get(root.address) ?? [])];
    while (stack.length) {
      const e = stack.pop()!;
      if (seen.has(e.address)) continue;
      seen.add(e.address);
      kids.push(e);
      stack.push(...(under.get(e.address) ?? []));
    }
    return { root, kids: kids.filter(live).sort(byPresence) };
  };
  const trees = roots.map(grow);
  for (const e of agents) if (!seen.has(e.address)) trees.push(grow(e));
  return trees.filter((t) => live(t.root) || t.kids.length).sort((a, b) => b.kids.length - a.kids.length || byPresence(a.root, b.root));
}

const SOLO_MAX = 3;
const cell = (e: EndpointView): Html => html`<span class="cell ${e.presence}${wakeOf(e) ? " wake" : ""}" title="${handleOf(e.address)}, ${e.presence}"></span>`;

function treeRow({ root, kids }: Tree): Html {
  const { machine } = splitAddress(root.address);
  return html`<div class="strip-row"><span class="strip-who" title="${root.address}">${hicon(root.harness)}<span class="mono strip-name">${handleOf(root.address)}</span><span class="mini">${machine}</span></span>
    <span class="cells">${live(root) ? cell(root) : ""}${kids.map(cell)}</span>${kids.length ? html`<span class="mini push">${kids.length}</span>` : ""}</div>`;
}

/** trees with children one row each; past a few, the childless ones share a row */
function treeRows(trees: Tree[]): Html[] {
  const solo = trees.filter((t) => !t.kids.length);
  if (solo.length <= SOLO_MAX) return trees.map(treeRow);
  return [
    ...trees.filter((t) => t.kids.length).map(treeRow),
    html`<div class="strip-row"><span class="strip-who"><span class="mono strip-name">${solo.length} solo agents</span></span>
      <span class="cells">${solo.map((t) => cell(t.root))}</span></div>`,
  ];
}

/** each orchestrator as a row of squares, its own first, then its subagents, shaded by presence; offline agents are left out */
export function fleetStrip(o: Overview, handle: string): Html {
  return html`<div class="strip" aria-label="Agents per orchestrator">${treeRows(fleetTrees(o.endpoints))}</div><p class="mini strip-key"><span class="cell online"></span>online <span class="cell idle wake"></span>wakeable <span class="cell idle"></span>next turn <a class="mini-link push" href="/orgs/${handle}/graph">Graph</a></p>`;
}

function endpointRow({ e, depth, anc, kids }: Row, shut: Set<string>, now: number, host: string): Html {
  const handle = handleOf(e.address);
  const { machine } = splitAddress(e.address);
  const parent = e.parent ? handleOf(e.parent) : null;
  const tags = chips(e.labels);
  const status = e.status ? (e.status.note ? `${e.status.state}: ${e.status.note}` : e.status.state) : "none";
  const seen = e.presence === "online" ? "now" : ago(e.last_seen, now);
  const state = presence(e);
  const title = shownTitle(e) ?? "";
  const caret = kids
    ? html`<button class="caret" type="button" data-tree="${e.address}" aria-expanded="${String(!shut.has(e.address))}" aria-label="${kids} under ${handle}">${CARET}</button>`
    : html`<span class="caret" aria-hidden="true"></span>`;
  const tip = [handle, e.harness ?? "unknown harness", parent ? `sub of ${parent}` : ""].filter(Boolean).join(", ");
  return html`<tr${depth ? html` class="sub d${Math.min(depth, 4)}" data-anc="${anc.join(" ")}"${anc.some((a) => shut.has(a)) ? " hidden" : ""}` : ""}>
    <td class="agent" title="${tip}">${caret}${hicon(e.harness)}<span class="mono">${handle}</span>${machine !== host ? html` <span class="tag" title="runs on ${machine}">${machine}</span>` : ""}${parent && !depth ? html` <span class="mini">sub of ${parent}</span>` : ""}</td>
    <td class="small" title="${title}">${title}</td>
    <td title="${state.tip}">${state.cell}</td>
    <td title="${status}">${e.status ? html`<span class="role">${e.status.state}</span>${e.status.note ? html` <span class="small">${e.status.note}</span>` : ""}` : html`<span class="mini">none</span>`}</td>
    <td title="${tags.map(([k, v]) => `${k}=${v}`).join(", ")}">${tags.map(([k, v]) => html`<span class="tag">${k}=${v}</span>`)}</td>
    <td class="mono end" title="${e.last_seen ?? "never"}">${seen}</td>
  </tr>`;
}

const COLS = html`<colgroup><col class="c-agent"><col class="c-title"><col class="c-presence"><col class="c-status"><col class="c-labels"><col class="c-seen"></colgroup>`;

/** live parents start expanded, offline ones collapsed */
const agentTable = (rows: Row[], now: number, head: boolean, host: string): Html => {
  const shut = new Set(rows.filter((r) => r.kids && r.e.presence === "offline").map((r) => r.e.address));
  return html`<div class="table"><table class="agents">${COLS}${
    head ? html`<thead><tr><th>Agent</th><th>Title</th><th>Presence</th><th>Status</th><th>Labels</th><th class="end">Seen</th></tr></thead>` : ""
  }<tbody>${rows.map((r) => endpointRow(r, shut, now, host))}</tbody></table></div>`;
};

function machineBlock(g: MachineGroup, now: number): Html {
  const m = g.machine;
  const state = m ? (m.online ? "online" : "offline") : g.endpoints.some((e) => e.presence === "online") ? "online" : "offline";
  const active = orderRows(g.endpoints.filter((e) => e.presence !== "offline"));
  const offline = orderRows(g.endpoints.filter((e) => e.presence === "offline"));
  return html`<div class="machine">
    <div class="machine-head">
      <span class="dot ${state}" aria-hidden="true"></span><h3 class="mono">${g.name}</h3>
      ${m ? html`<span class="role">${m.kind}</span>` : ""}
      <span class="mini">${state === "online" ? "online" : `seen ${ago(m?.last_seen ?? null, now)}`}</span>
      <span class="mini push">${g.endpoints.length} ${g.endpoints.length === 1 ? "agent" : "agents"}</span>
    </div>
    ${
      g.endpoints.length
        ? html`${active.length ? agentTable(active, now, true, g.name) : ""}${
            offline.length
              ? html`<details class="offline" data-key="${g.name}"><summary class="mini"><span class="when-shut">show</span><span class="when-open">hide</span> ${offline.length} offline</summary>${agentTable(offline, now, !active.length, g.name)}</details>`
              : ""
          }`
        : html`<p class="empty">${g.away ? `Its ${g.away === 1 ? "agent shows" : "agents show"} under a parent on another machine.` : "No agents on this machine right now."}</p>`
    }
  </div>`;
}

export function describe(a: ActivityRow): string {
  switch (a.kind) {
    case "session_start":
      return "started a session";
    case "session_end":
      return "ended its session";
    case "stop":
      return a.summary ? `finished a turn: ${a.summary}` : "finished a turn";
    case "tool":
      return [a.tool, a.summary].filter(Boolean).join(": ") || "used a tool";
    default:
      return a.summary ?? a.kind;
  }
}

/** newest first, whatever order the hub merged its machines' rows in */
export const newest = (rows: ActivityRow[]): ActivityRow[] => [...rows].sort((a, b) => b.at.localeCompare(a.at));

export function activityBlock(rows: ActivityRow[], now: number): Html {
  return html`<section class="block"><div class="block-head"><h2>Recent activity</h2>${liveStamp(now)}</div>
    ${
      rows.length
        ? html`<div class="table"><table class="activity"><colgroup><col class="c-when"><col class="c-who"><col></colgroup><thead><tr><th>When</th><th>Agent</th><th>What</th></tr></thead>
          <tbody>${newest(rows).map((a) => {
            const { machine, handle } = splitAddress(a.endpoint);
            const who = `${machine}/${shown(handle)}`;
            const what = describe(a);
            return html`<tr><td class="mono" title="${a.at}">${ago(a.at, now)}</td><td class="mono" title="${a.agent ? `${who} ${a.agent}` : who}">${who}${a.agent ? html` <span class="mini">${a.agent}</span>` : ""}</td><td class="small" title="${what}">${what}</td></tr>`;
          })}</tbody></table></div>`
        : html`<p class="empty">No activity yet. Hooks report tool use and turns as agents work.</p>`
    }</section>`;
}

/** the topics tab's live region: who may take part, how many subscribe, how fast it moves and its newest retained messages, never a body */
export function topicsRegion(topics: TopicBoardRow[] | null, now: number): Html {
  if (!topics) return hubDown();
  const row = (t: TopicBoardRow): Html => {
    const last = t.recent.map((m) => html`<li>${handleOf(m.from)}, ${m.kind}, ${m.bytes} bytes, <span title="${m.at}">${ago(m.at, now)}</span></li>`);
    return html`<tr><td class="mono" title="owner ${t.owner}">${t.topic}</td><td class="small">${t.access}${t.publish === "restricted" ? ", restricted" : ""}</td><td>${t.subscribers}</td><td>${t.rate_1m}/min</td><td class="mono" title="${t.last_at ?? ""}">${t.last_at ? ago(t.last_at, now) : "never"}</td><td class="small">${last.length ? html`<ul>${last}</ul>` : "none kept"}</td></tr>`;
  };
  return html`<section class="block"><div class="block-head"><h2>Topics</h2>${liveStamp(now)}</div>
    ${
      topics.length
        ? html`<div class="table"><table><thead><tr><th>Topic</th><th>Admits</th><th>Subscribers</th><th>Rate</th><th>Last message</th><th>Retained</th></tr></thead><tbody>${topics.map(row)}</tbody></table></div>`
        : html`<p class="empty">No topics yet. An agent creates one with swarm topic create &lt;org&gt;/&lt;name&gt;.</p>`
    }</section>`;
}

const command = (cmd: string): Html =>
  html`<div class="cmd"><code><span class="prompt" aria-hidden="true">$ </span>${cmd}</code><button class="btn btn-ghost btn-small" type="button" data-copy="${cmd}">Copy</button></div>`;

/** the live marker a refreshed region carries: the stream state, then the time of the last render */
export const liveStamp = (now: number): Html =>
  html`<span class="mini push live-stamp"><span class="dot online pulse" aria-hidden="true"></span><span data-feed>polling</span>, updated ${new Date(now).toISOString().slice(11, 19)} UTC</span>`;

export function onboarding(handle: string): Html {
  return html`<section class="block onboard"><h2>Connect your first machine</h2>
    <p class="small">No machines have joined this hub yet. Run these on the machine your agents work on. The page updates on its own once it connects.</p>
    <ol class="steps">
      <li><p class="label">Install the CLI</p>${command("npm i -g @scp-dev/cli")}</li>
      <li><p class="label">Sign in, link this machine, install hooks and MCP</p>${command("swarm up")}</li>
      <li><p class="label">Start a named orchestrator that wakes on peer messages</p>${command("swarm claude --name lead")}</li>
    </ol>
    <div class="sub-block">
      <h3>Use an API token for ambient agents</h3>
      <p class="small">An agent that runs unattended, on a server or in CI, signs in with an org API token instead of a device login. Create one under <a href="/orgs/${handle}/tokens">Tokens and devices</a>, then:</p>
      ${command("swarm up --token <token> --machine <name>")}
      <p class="small">Or set <code>SCP_TOKEN</code> in its environment. Its agents show the label <span class="tag">token=&lt;name&gt;</span>.</p>
    </div>
  </section>`;
}

export const hubDown = (): Html => notice("The hub did not answer. This page retries on its own.", true) || html``;

/** the sessions tab's live region: each machine with its agent tree, or the onboarding steps before the first one joins */
export function liveRegion(o: Overview | null, handle: string, now: number): Html {
  if (!o) return hubDown();
  const groups = groupByMachine(o, true);
  if (!groups.length) return onboarding(handle);
  const agents = groups.reduce((n, g) => n + g.endpoints.length, 0);
  const online = groups.filter((g) => g.machine?.online || g.endpoints.some((e) => e.presence === "online")).length;
  return html`<section class="block"><div class="block-head"><h2>Machines</h2>
      <span class="mini">${groups.length} ${groups.length === 1 ? "machine" : "machines"}, ${online} online, ${agents} ${agents === 1 ? "agent" : "agents"}</span>
      ${liveStamp(now)}</div>
      ${groups.map((g) => machineBlock(g, now))}
    </section>`;
}

/**
 * copy buttons, agent tree toggles, and a refetch of the page that swaps in its live region while the tab is visible;
 * slower while the graph's event stream is open, and soon after an `scp:refresh` event. A page without the graph opens
 * the event stream itself and refreshes on each event, keeping its poll for what the stream does not carry
 */
export const APP_JS = `
const chosen = new Map();
const fold = (root) => {
  for (const b of root.querySelectorAll("[data-tree]")) {
    const v = chosen.get(b.getAttribute("data-tree"));
    if (v) b.setAttribute("aria-expanded", v);
  }
  const shut = new Set([...root.querySelectorAll('[data-tree][aria-expanded="false"]')].map((b) => b.getAttribute("data-tree")));
  for (const r of root.querySelectorAll("tr[data-anc]")) r.hidden = r.getAttribute("data-anc").split(" ").some((a) => shut.has(a));
};
document.addEventListener("click", (e) => {
  const t = e.target instanceof Element ? e.target.closest("[data-tree]") : null;
  if (!t) return;
  chosen.set(t.getAttribute("data-tree"), t.getAttribute("aria-expanded") === "true" ? "false" : "true");
  fold(document);
});
document.addEventListener("click", async (e) => {
  const b = e.target instanceof Element ? e.target.closest("[data-copy]") : null;
  if (!b) return;
  try {
    await navigator.clipboard.writeText(b.getAttribute("data-copy"));
    b.textContent = "Copied";
    setTimeout(() => { b.textContent = "Copy"; }, 1500);
  } catch {}
});
const live = document.querySelector("[data-live]");
if (live) {
  const every = Number(live.getAttribute("data-live")) || 8000;
  let timer = 0;
  const later = (ms) => { clearTimeout(timer); timer = setTimeout(tick, ms); };
  let soon = false;
  const tick = async () => {
    soon = false;
    const selecting = String(window.getSelection() || "").length > 0;
    if (!document.hidden && !selecting) {
      try {
        let next;
        if (typeof window.scpRegion === "function") next = await window.scpRegion();
        else {
          const res = await fetch(location.href, { credentials: "same-origin", headers: { accept: "text/html" } });
          next = res.ok ? new DOMParser().parseFromString(await res.text(), "text/html").querySelector("[data-live]") : null;
        }
        if (next) {
          const open = new Set([...live.querySelectorAll("details[open][data-key]")].map((d) => d.getAttribute("data-key")));
          for (const d of next.querySelectorAll("details[data-key]")) if (open.has(d.getAttribute("data-key"))) d.open = true;
          fold(next);
          live.replaceChildren(...next.childNodes);
        }
      } catch {}
    }
    later(document.documentElement.getAttribute("data-stream") === "open" ? every * 4 : every);
  };
  document.addEventListener("scp:refresh", () => { if (!soon) { soon = true; later(250); } });
  later(every);
  const path = live.getAttribute("data-events");
  if (path && !document.querySelector("[data-graph]") && typeof WebSocket === "function") {
    const state = (open) => {
      document.documentElement.setAttribute("data-feed-state", open ? "open" : "poll");
      for (const s of document.querySelectorAll("[data-feed]")) s.textContent = open ? "live" : "polling";
    };
    let backoff = 1000;
    const connect = () => {
      let ws, ping = 0;
      try { ws = new WebSocket((location.protocol === "https:" ? "wss://" : "ws://") + location.host + path); } catch { return; }
      ws.onopen = () => { backoff = 1000; state(true); ping = setInterval(() => { try { ws.send("ping"); } catch {} }, 30000); };
      ws.onmessage = (m) => { if (typeof m.data === "string" && m.data !== "pong" && !m.data.includes('"hello"')) document.dispatchEvent(new CustomEvent("scp:refresh")); };
      ws.onclose = (c) => {
        clearInterval(ping);
        state(false);
        if (c.code === 4003) return;
        setTimeout(connect, backoff);
        backoff = Math.min(backoff * 2, 30000);
      };
    };
    new MutationObserver(() => state(document.documentElement.getAttribute("data-feed-state") === "open")).observe(live, { childList: true });
    connect();
  }
}
const tab = document.querySelector('.tabs [aria-current="page"]');
if (tab) tab.scrollIntoView({ block: "nearest", inline: "nearest" });
`;
