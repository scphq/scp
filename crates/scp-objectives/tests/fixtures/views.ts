// Writes views.json: real answers of the TS engine, which the Rust client's types must decode. Run: bun crates/scp-objectives/tests/fixtures/views.ts
import { Database } from "bun:sqlite";
import { writeFileSync } from "node:fs";
import type { ObjCaller, ObjPrincipalView } from "../../../../packages/core/src/obj-types";
import { type ObjEndpointState, type ObjHost, Objectives } from "../../../../packages/core/src/objectives";

const db = new Database(":memory:");
let now = Date.parse("2026-12-09T12:00:00Z");
const principals = new Map<string, ObjPrincipalView>([
  ["ep_human", { id: "ep_human", kind: "human", address: "local/", name: "human" }],
  ["ep_lane", { id: "ep_lane", kind: "agent", address: "local/lane", name: "lane" }],
]);
const endpoints = new Map<string, ObjEndpointState>();
let sent = 0;
const host: ObjHost = {
  home: () => "local",
  isHome: (s) => s === "local" || s === "me",
  now: () => now,
  hash: (v) => v,
  principal: (id) => principals.get(id) ?? null,
  resolve: (input) => {
    const handle = input.replace(/^local\//, "");
    for (const p of principals.values()) if (p.name === handle) return p.id;
    return null;
  },
  ancestors: () => [],
  authority: () => false,
  steward: (id) => id === "ep_human",
  myAgents: () => "all",
  endpoint: (id) => endpoints.get(id) ?? null,
  request: () => ({ id: `msg_${++sent}` }),
  redact: (t) => t,
  startChat: () => {},
  endChat: () => {},
  chatMessage: () => {},
  purgeThread: () => {},
  secret: () => null,
  deliver: () => {},
  emit: () => {},
};
const obj = new Objectives({ all: <T>(q: string, ...p: (string | number | null)[]) => db.query(q).all(...p) as T[] }, (fn) => db.transaction(fn)(), host);
obj.migrate();
const human: ObjCaller = { principal: "ep_human", kind: "human", steward: true };
const lane: ObjCaller = { principal: "ep_lane", kind: "agent", steward: false };
// biome-ignore lint/suspicious/noExplicitAny: answers are recorded as they are
const call = (caller: ObjCaller, method: string, params: Record<string, unknown>): any => obj.call(caller, method, params);

const out: Record<string, unknown> = {};
out.obj_space_create = call(human, "obj_space_create", {
  slug: "scp",
  key: "SCP",
  name: "SCP",
  cycles: { weeks: 2, starts_on: "2026-12-07", upcoming: 2, rollover: true },
});
out.obj_space_member = call(human, "obj_space_member", { space: "local/scp", principal: "ep_lane", role: "member" });
out.label = call(human, "obj_put", { type: "label", space: "local/scp", name: "rust", color: "#dea584" });
const project = call(human, "obj_create", { space: "local/scp", kind: "project", title: "Objectives", target_on: "2027-01-31" });
const initiative = call(human, "obj_create", { space: "local/scp", kind: "initiative", title: "Protocol 1.2" });
call(human, "obj_update", { item: project.id, set: { initiatives: [initiative.id] } });
out.obj_create = call(human, "obj_create", {
  parent: project.short_id,
  kind: "issue",
  title: "Port the engine",
  priority: "high",
  estimate: 3,
  labels: ["rust"],
  agent: "ep_lane",
  due: "2026-12-20",
  external: { tracker: { id: "T-9", url: "https://tracker.example/T-9", synced_at: "2026-12-09T12:00:00Z" } },
});
const issue = out.obj_create as { id: string; short_id: string; version: number };
const blocker = call(human, "obj_create", { parent: project.short_id, kind: "issue", title: "Blocker" });
out.obj_update = call(human, "obj_update", { item: issue.id, set: { state: "in_progress" }, if_version: issue.version });
out.comment = call(lane, "obj_put", { type: "comment", item: issue.id, body: "Which store first?", kind: "question" });
out.relation = call(human, "obj_put", { type: "relation", item: issue.id, relation: "blocked_by", to: blocker.short_id });
out.link = call(lane, "obj_put", { type: "link", item: issue.id, url: "https://github.com/scphq/scp/pull/1", title: "PR" });
out.update = call(human, "obj_put", { type: "update", item: project.id, body: "on track", health: "on_track" });
now += 60_000;
out.obj_get = call(human, "obj_get", { item: issue.short_id, include: ["children", "comments", "relations", "links", "updates", "events"] });
out.obj_get_project = call(human, "obj_get", { item: project.short_id });
out.obj_get_initiative = call(human, "obj_get", { item: initiative.short_id });
out.obj_items = call(human, "obj_items", { space: "local/scp", count: true, sort: [{ field: "priority", dir: "asc" }] });
out.obj_items_decisions = call(human, "obj_items", { view: "decisions" });
out.obj_spaces = call(human, "obj_spaces", {});
out.states = call(human, "obj_records", { type: "state", space: "local/scp" });
out.labels = call(human, "obj_records", { type: "label", space: "local/scp" });
out.cycles = call(human, "obj_records", { type: "cycle", space: "local/scp" });
out.obj_events = call(human, "obj_events", { space: "local/scp" });
out.obj_inbox = call(lane, "obj_inbox", {});
out.obj_context = call(human, "obj_context", { item: issue.id });
out.obj_claim = call(lane, "obj_claim", { item: blocker.short_id });
out.obj_subscribe = call(human, "obj_subscribe", { item: issue.id, on: true });
out.obj_inbox_mark = call(lane, "obj_inbox_mark", { all: true, read: true });
out.obj_release = call(human, "obj_release", { agent: "ep_lane", to: "none" });
out.obj_batch = call(human, "obj_batch", { ops: [{ method: "obj_update", params: { item: issue.id, set: { title: "Port the engine to Rust" } } }] });
out.obj_rm = call(human, "obj_rm", { type: "link", id: (out.link as { id: string }).id });
writeFileSync(new URL("./views.json", import.meta.url), `${JSON.stringify(out, null, 2)}\n`);
