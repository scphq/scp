import { describe, expect, test } from "bun:test";
import { evalFilter, toChips, toFilter } from "../src/data/filter";
import { MockServer } from "../src/data/mock-server";
import { categoryOf, group, matches, query } from "../src/data/query";
import { createRpcSource } from "../src/data/rpc-source";
import { Store } from "../src/data/store";
import { RelayError } from "@scp-dev/core";
import { call, objectivesClient } from "../src/data/transport";
import type { ItemView, WireFilter } from "../src/data/wire";

async function started(issues = 0) {
  const server = new MockServer({ issues });
  const store = new Store(createRpcSource(server));
  await store.start();
  return { server, store };
}

describe("rpc source over the mock server", () => {
  test("loads every item kind with the contract's shapes", async () => {
    const { store } = await started();
    const ws = store.index.ws;
    expect(ws.me).toBe("mb_1");
    expect(ws.spaces.map((s) => s.key)).toEqual(["SCP", "HUB", "WEB"]);
    expect(ws.issues.length).toBe(40);
    expect(ws.projects.length).toBe(8);
    expect(ws.initiatives.length).toBe(3);
    expect(ws.states.filter((s) => s.spaceId === ws.spaces[0]!.id).map((s) => s.id)).toEqual([
      "triage",
      "backlog",
      "todo",
      "in_progress",
      "in_review",
      "blocked",
      "done",
      "canceled",
    ]);
    const sub = ws.issues.find((i) => i.title.startsWith("Command palette"))!;
    expect(sub.parentId).toBe(ws.issues.find((i) => i.title.startsWith("Design system"))!.id);
    expect(sub.projectId).toBe(ws.projects.find((p) => p.name === "Objectives: UI")!.id);
    expect(ws.actors.find((a) => a.name === "obj-ui")?.status?.note).toContain("design system");
  });

  test("pages a large space in full", async () => {
    const { store } = await started(2500);
    expect(store.index.ws.issues.length).toBe(2540);
  });

  test("the decision queue puts my needs-human items first, with a reason", async () => {
    const { store } = await started();
    const d = store.index.decisions;
    expect(d.length).toBeGreaterThan(2);
    expect(d[0]!.reason).toBe("review");
    for (const { issue } of d.filter((x) => x.reason === "review")) {
      expect(issue.ownerId).toBe("mb_1");
      expect(store.index.state.get(`${issue.spaceId}/${issue.stateId}`)?.needsHuman).toBe(true);
    }
    expect(d.map((x) => x.reason)).toEqual(
      [...d.map((x) => x.reason)].sort(
        (a, b) => ["review", "blocked", "mention", "unassigned"].indexOf(a) - ["review", "blocked", "mention", "unassigned"].indexOf(b),
      ),
    );
  });

  test("an update applies at once and the server's view replaces it", async () => {
    const { store, server } = await started();
    const issue = store.index.ws.issues.find((i) => i.stateId === "todo")!;
    const pending = store.mutate({ op: "issue.update", ids: [issue.id], patch: { stateId: "in_progress" } });
    expect(store.index.issue.get(issue.id)!.stateId).toBe("in_progress");
    await pending;
    expect(store.index.issue.get(issue.id)!.version).toBe(issue.version + 1);
    expect(server.db.items.get(issue.id)!.state_category).toBe("started");
  });

  test("a refused write rolls back by reloading", async () => {
    const { store } = await started();
    const issue = store.index.ws.issues[0]!;
    await expect(store.mutate({ op: "issue.update", ids: [issue.id], patch: { stateId: "nope" } })).rejects.toThrow("Unknown state");
    expect(store.index.issue.get(issue.id)!.stateId).toBe(issue.stateId);
  });

  test("a batch update is one obj_batch, applied to every id", async () => {
    const { store } = await started();
    const ids = store.index.ws.issues.slice(0, 3).map((i) => i.id);
    await store.mutate({ op: "issue.update", ids, patch: { priority: 4 } });
    for (const id of ids) expect(store.index.issue.get(id)!.priority).toBe(4);
  });

  test("create returns the new short id in the space", async () => {
    const { store } = await started();
    const space = store.index.ws.spaces[1]!;
    const d = await store.mutate({ op: "issue.create", spaceId: space.id, title: "New thing", set: { priority: 2 } });
    const created = store.index.issue.get(d.id!)!;
    expect(created.key).toMatch(/^HUB-\d+$/);
    expect(created.priority).toBe(2);
    expect(created.ownerId).toBe("mb_1");
  });

  test("live events from another writer reach the store", async () => {
    const { store, server } = await started();
    const issue = store.index.ws.issues[3]!;
    await call<ItemView>(server, "obj_update", { item: issue.key, set: { title: "Renamed elsewhere" } });
    expect(store.index.issue.get(issue.id)!.title).toBe("Renamed elsewhere");
  });

  test("detail carries comments, links, relations and events", async () => {
    const { store } = await started();
    const issue = store.index.ws.issues.find((i) => i.title.startsWith("Objectives data model"))!;
    await store.loadDetail(issue.id);
    const d = store.detail(issue.id)!;
    expect(d.body).toContain("Short ids");
    expect(d.links.map((l) => l.kind).sort()).toEqual(["attachment", "commit", "doc", "pr"]);
    expect(d.relations.length).toBeGreaterThan(0);
    expect(d.activity.length).toBeGreaterThan(0);
  });

  test("an inbox mark updates unread", async () => {
    const { store } = await started();
    const unread = store.index.ws.unread;
    const n = store.index.ws.notifications.find((x) => !x.readAt)!;
    await store.mutate({ op: "inbox.mark", ids: [n.id], read: true });
    expect(store.index.ws.unread).toBe(unread - 1);
  });

  test("a status update sets project health", async () => {
    const { store } = await started();
    const p = store.index.ws.projects[0]!;
    await store.mutate({ op: "update.create", targetId: p.id, health: "off_track", body: "slipping" });
    expect(store.index.project.get(p.id)!.health).toBe("off_track");
  });
});

describe("filters", () => {
  const ctx = (vals: Record<string, unknown>) => ({ me: "mb_1", today: "2026-12-09", get: (f: string) => vals[f] ?? null });

  test("priority compares by urgency, none last", () => {
    const f = { field: "priority", op: "lte" as const, value: "high" };
    expect(evalFilter(f, ctx({ priority: 1 }))).toBe(true);
    expect(evalFilter(f, ctx({ priority: 2 }))).toBe(true);
    expect(evalFilter(f, ctx({ priority: 3 }))).toBe(false);
    expect(evalFilter(f, ctx({ priority: 0 }))).toBe(false);
  });

  test("me, null and relative dates", () => {
    expect(evalFilter({ field: "owner", op: "eq", value: "me" }, ctx({ owner: "mb_1" }))).toBe(true);
    expect(evalFilter({ field: "agent", op: "null" }, ctx({}))).toBe(true);
    expect(evalFilter({ field: "due", op: "lt", value: "+7d" }, ctx({ due: "2026-12-12" }))).toBe(true);
    expect(evalFilter({ field: "due", op: "lt", value: "+7d" }, ctx({ due: "2026-12-30" }))).toBe(false);
  });

  test("and, or, not and label sets", () => {
    const f = {
      and: [
        {
          or: [
            { field: "a", op: "eq" as const, value: 1 },
            { field: "a", op: "eq" as const, value: 2 },
          ],
        },
        { not: { field: "labels", op: "has" as const, value: "x" } },
      ],
    };
    expect(evalFilter(f, ctx({ a: 2, labels: ["y"] }))).toBe(true);
    expect(evalFilter(f, ctx({ a: 2, labels: ["x"] }))).toBe(false);
    expect(evalFilter(f, ctx({ a: 3, labels: [] }))).toBe(false);
  });

  test("chips round-trip through the JSON form", () => {
    const chips = { priority: [1, 2], owner: ["mb_1"], labels: ["l1"] };
    expect(toChips(toFilter(chips))).toEqual(chips);
    expect(toChips({ or: [] })).toBeNull();
  });

  test("the client filter agrees with the server's on the seed", async () => {
    const { store, server } = await started(300);
    const ix = store.index;
    const filters = [
      { field: "state_category", op: "eq", value: "started" },
      {
        and: [
          { field: "priority", op: "lte", value: "high" },
          { field: "agent", op: "not_null" },
        ],
      },
      { field: "needs_human", op: "eq", value: true },
      { field: "owner", op: "eq", value: "me" },
    ] as WireFilter[];
    for (const f of filters) {
      const local = new Set(query(ix, f).map((i) => i.id));
      const remote = new Set<string>();
      let cursor: string | null = null;
      do {
        const page: { items: ItemView[]; cursor: string | null } = await call(server, "obj_items", {
          filter: { and: [f, { field: "kind", op: "eq", value: "issue" }] },
          limit: 200,
          ...(cursor ? { cursor } : {}),
        });
        for (const i of page.items) remote.add(i.id);
        cursor = page.cursor;
      } while (cursor);
      expect(local).toEqual(remote);
    }
  });

  test("grouping by state follows the space's workflow order", async () => {
    const { store } = await started();
    const ix = store.index;
    const space = ix.ws.spaces[0]!;
    const groups = group(
      ix,
      ix.ws.issues.filter((i) => i.spaceId === space.id),
      "state",
      space.id,
    );
    expect(groups.map((g) => g.key)).toEqual(["triage", "backlog", "todo", "in_progress", "in_review", "blocked", "done", "canceled"]);
    for (const g of groups) for (const i of g.issues) expect(i.stateId).toBe(g.key);
    expect(matches(ix, ix.ws.issues[0]!, null)).toBe(true);
    expect(categoryOf(ix, ix.ws.issues.find((i) => i.stateId === "in_review")!)).toBe("started");
  });
});

describe("review fixes", () => {
  test("a blocked-by relation goes out as the contract's relation param and reads back from both ends", async () => {
    const { store, server } = await started();
    const [a, b] = store.index.ws.issues.filter((i) => i.stateId === "todo");
    await store.mutate({ op: "relation.create", fromId: a!.id, toId: b!.id, type: "blocks" });
    const stored = server.db.relations.at(-1)!;
    expect([stored.type, stored.from, stored.to]).toEqual(["blocks", a!.id, b!.id]);
    await store.loadDetail(b!.id);
    const { relationsOf } = await import("../src/data/query");
    expect(relationsOf(store.index, b!.id, store.detail(b!.id)!.relations).find((r) => r.issue.id === a!.id)?.kind).toBe("blocked by");
    const raw = await call<{ relation: string }>(server, "obj_put", { type: "relation", item: b!.key, to: a!.key, relation: "blocked_by" });
    expect(raw.relation).toBe("blocks");
  });

  test("a detail read that succeeds is kept when a newer one fails, and never replaces a newer one that landed", async () => {
    const server = new MockServer({});
    const base = createRpcSource(server);
    const gates: (() => void)[] = [];
    const plan: ("slow" | "fail" | "fast")[] = ["slow", "fail", "slow", "fast"];
    const source = {
      ...base,
      detail: async (id: string) => {
        const step = plan.shift();
        const n = 4 - plan.length;
        if (step === "fail") throw new Error("The objectives server answered 503.");
        const d = await base.detail(id);
        if (step === "slow") await new Promise<void>((r) => gates.push(r));
        return { ...d, body: `${step} ${n}` };
      },
    };
    const store = new Store(source);
    await store.start();
    const id = store.index.ws.issues[0]!.id;
    const first = store.loadDetail(id);
    while (!gates.length) await Bun.sleep(1);
    await expect(store.loadDetail(id)).rejects.toThrow("503");
    gates.shift()!();
    await first;
    expect(store.detail(id)?.body).toBe("slow 1");
    const older = store.loadDetail(id);
    while (!gates.length) await Bun.sleep(1);
    await store.loadDetail(id);
    expect(store.detail(id)?.body).toBe("fast 4");
    gates.shift()!();
    await older;
    expect(store.detail(id)?.body).toBe("fast 4");
  });

  test("an older reconciliation never restores a view a newer one removed", async () => {
    const server = new MockServer();
    const space = (await server.bootstrap()).spaces[0]!.address;
    const shared = await call<{ id: string }>(server, "obj_put", { type: "view", space, name: "shared", shared: true });
    let hold: Promise<void> | null = null;
    let release = () => {};
    let held = false;
    const slow = {
      bootstrap: () => server.bootstrap(),
      events: (l: Parameters<MockServer["events"]>[0]) => server.events(l),
      batch: async (c: Parameters<MockServer["batch"]>[0]) => {
        const out = await server.batch(c);
        if (hold && !held && c.some((x) => x.method === "obj_records" && (x.params as { type?: string }).type === "view")) {
          held = true;
          await hold;
        }
        return out;
      },
    };
    const store = new Store(createRpcSource(slow));
    await store.start();
    expect(store.index.ws.views.some((v) => v.id === shared.id)).toBe(true);
    hold = new Promise<void>((r) => (release = r));
    await call(server, "obj_put", { type: "label", space, name: "first" });
    for (let i = 0; i < 100 && !held; i++) await Bun.sleep(5);
    expect(held).toBe(true);
    await call(server, "obj_rm", { type: "view", id: shared.id });
    await call(server, "obj_put", { type: "label", space, name: "second" });
    await Bun.sleep(50);
    release();
    for (let i = 0; i < 40; i++) await Bun.sleep(5);
    expect(store.index.ws.views.some((v) => v.id === shared.id)).toBe(false);
  });

  test("a space that becomes visible across a reconnect whose snapshot fails once still loads", async () => {
    const server = new MockServer();
    const hidden = (await server.bootstrap()).spaces.at(-1)!.address;
    let granted = false;
    let failing = false;
    const visible = <T extends { address: string }>(spaces: T[]) => (granted ? spaces : spaces.filter((sp) => sp.address !== hidden));
    const gated = {
      bootstrap: async () => {
        const b = await server.bootstrap();
        return { ...b, spaces: visible(b.spaces) };
      },
      events: (l: Parameters<MockServer["events"]>[0]) => server.events(l),
      batch: async (c: Parameters<MockServer["batch"]>[0]) => {
        const out = await server.batch(c);
        return out.map((r, k) => {
          const x = c[k]!;
          if (failing && x.method === "obj_items" && (x.params as { space?: string }).space === hidden) {
            failing = false;
            return { error: { code: -32603, message: "unavailable" } };
          }
          if (x.method === "obj_spaces" && "result" in r) {
            const res = r.result as { spaces: { address: string }[] };
            return { result: { ...res, spaces: visible(res.spaces) } };
          }
          return r;
        });
      },
    };
    const store = new Store(createRpcSource(gated));
    await store.start();
    const spaceId = server.db.spaces.find((sp) => sp.address === hidden)!.id;
    expect(store.index.ws.spaces.some((sp) => sp.id === spaceId)).toBe(false);
    granted = true;
    failing = true;
    store.receive({ kind: "status", open: false });
    store.receive({ kind: "status", open: true });
    for (let i = 0; i < 60 && !store.index.ws.issues.some((x) => x.spaceId === spaceId); i++) await Bun.sleep(50);
    expect(store.index.ws.spaces.some((sp) => sp.id === spaceId)).toBe(true);
    expect(store.index.ws.issues.some((x) => x.spaceId === spaceId)).toBe(true);
  });

  test("an older server view never overwrites a newer one", async () => {
    const { store } = await started();
    const issue = store.index.ws.issues[5]!;
    store.apply({ issues: [{ ...issue, title: "newer", version: issue.version + 2 }] });
    store.apply({ issues: [{ ...issue, title: "older", version: issue.version + 1 }] });
    expect(store.index.issue.get(issue.id)!.title).toBe("newer");
  });

  test("a pending edit survives a live view that lands before its response", async () => {
    const server = new MockServer({ latency: 30 });
    const store = new Store(createRpcSource(server));
    await store.start();
    const issue = store.index.ws.issues.find((i) => i.stateId === "todo")!;
    const pending = store.mutate({ op: "issue.update", ids: [issue.id], patch: { priority: 4 } });
    store.apply({ issues: [{ ...issue, title: "renamed elsewhere", version: issue.version + 1 }] });
    expect(store.index.issue.get(issue.id)!.priority).toBe(4);
    expect(store.index.issue.get(issue.id)!.title).toBe("renamed elsewhere");
    await pending;
    expect(store.index.issue.get(issue.id)!.priority).toBe(4);
  });

  test("a delta that arrives during a reload is replayed over it", async () => {
    const server = new MockServer({ latency: 20 });
    const store = new Store(createRpcSource(server));
    await store.start();
    const issue = store.index.ws.issues[2]!;
    const reload = store.reload();
    store.apply({ issues: [{ ...issue, title: "during reload", version: issue.version + 5 }] });
    await reload;
    expect(store.index.issue.get(issue.id)!.title).toBe("during reload");
  });

  test("archiving an item removes it from the lists", async () => {
    const { store, server } = await started();
    const issue = store.index.ws.issues[4]!;
    await call(server, "obj_update", { item: issue.key, set: { archived: true } });
    await call(server, "obj_update", { item: issue.key, set: { title: "touch after archive" } });
    expect(store.index.issue.get(issue.id)).toBeUndefined();
  });

  test("the core client packs the calls of one tick into RPC batches of at most 20", async () => {
    const { server, store } = await started(60);
    const sizes: number[] = [];
    const counted = {
      ...server,
      batch: (c: Parameters<MockServer["batch"]>[0]) => {
        sizes.push(c.length);
        return server.batch(c);
      },
    };
    const client = objectivesClient(counted as unknown as MockServer);
    const ids = store.index.ws.issues.slice(0, 45).map((i) => i.id);
    const got = await Promise.all(ids.map((id) => client.get(id)));
    expect(got.map((g) => g.id)).toEqual(ids);
    expect(sizes).toEqual([20, 20, 5]);
    const refused = await client.get("obj_missing").catch((e: unknown) => e);
    expect(refused).toBeInstanceOf(RelayError);
    expect((refused as RelayError).code).toBe("not_found");
  });

  test("bulk edits past objBatchOps go out in several batches", async () => {
    const { store, server } = await started(300);
    const ids = store.index.ws.issues.slice(0, 250).map((i) => i.id);
    await store.mutate({ op: "issue.update", ids, patch: { estimate: 13 } });
    for (const id of ids) expect(server.db.items.get(id)!.estimate).toBe(13);
  });

  test("an event without an item snapshot refetches the item", async () => {
    const server = new MockServer();
    const bare = {
      bootstrap: () => server.bootstrap(),
      batch: (c: Parameters<MockServer["batch"]>[0]) => server.batch(c),
      events: (l: Parameters<MockServer["events"]>[0]) =>
        server.events((e) => {
          if (e.type !== "obj") return l(e);
          const { item: _drop, ...rest } = e;
          l(rest);
        }),
    };
    const store = new Store(createRpcSource(bare));
    await store.start();
    const issue = store.index.ws.issues[6]!;
    await call(server, "obj_update", { item: issue.key, set: { title: "seen without a snapshot" } });
    for (let i = 0; i < 20 && store.index.issue.get(issue.id)!.title !== "seen without a snapshot"; i++) await Bun.sleep(5);
    expect(store.index.issue.get(issue.id)!.title).toBe("seen without a snapshot");
  });

  test("principals first seen in a result reach the store", async () => {
    const server = new MockServer();
    const stranger = { id: "ep_stranger", kind: "agent" as const, address: "acme/vm/stranger", name: "stranger", presence: "online" as const };
    const wrapped = {
      bootstrap: () => server.bootstrap(),
      events: (l: Parameters<MockServer["events"]>[0]) => server.events(l),
      batch: async (c: Parameters<MockServer["batch"]>[0]) =>
        (await server.batch(c)).map((r, k) =>
          c[k]!.method === "obj_get" && "result" in r
            ? { result: { ...(r.result as object), principals: { ...(r.result as { principals: object }).principals, [stranger.id]: stranger } } }
            : r,
        ),
    };
    const store = new Store(createRpcSource(wrapped));
    await store.start();
    expect(store.index.actor.get(stranger.id)).toBeUndefined();
    await store.loadDetail(store.index.ws.issues[0]!.id);
    await Bun.sleep(0);
    expect(store.index.actor.get(stranger.id)?.name).toBe("stranger");
  });

  test("a saved view stays in its space and cuts old completed work", async () => {
    const { store } = await started();
    const { viewScope } = await import("../src/pages/issues");
    const ix = store.index;
    const scp = ix.ws.spaces[0]!;
    const v = {
      id: "v",
      spaceId: scp.id,
      name: "v",
      ownerId: "mb_1",
      shared: false,
      layout: "list" as const,
      filter: null,
      group: "state" as const,
      sort: [],
      showCompleted: "none" as const,
    };
    const got = query(ix, viewScope(ix, v, null));
    expect(got.length).toBeGreaterThan(0);
    expect(got.every((i) => i.spaceId === scp.id && !["completed", "canceled"].includes(categoryOf(ix, i)))).toBe(true);
  });

  test("two quick edits to one issue land in the order they were made", async () => {
    const server = new MockServer();
    let first = true;
    const slowFirst = {
      bootstrap: () => server.bootstrap(),
      events: (l: Parameters<MockServer["events"]>[0]) => server.events(l),
      batch: async (c: Parameters<MockServer["batch"]>[0]) => {
        if (c[0]?.method === "obj_update" && first) {
          first = false;
          await Bun.sleep(40);
        }
        return server.batch(c);
      },
    };
    const store = new Store(createRpcSource(slowFirst));
    await store.start();
    const issue = store.index.ws.issues.find((i) => i.stateId === "todo")!;
    const a = store.mutate({ op: "issue.update", ids: [issue.id], patch: { title: "A" } });
    const b = store.mutate({ op: "issue.update", ids: [issue.id], patch: { title: "B" } });
    await Promise.all([a, b]);
    expect(server.db.items.get(issue.id)!.title).toBe("B");
    expect(store.index.issue.get(issue.id)!.title).toBe("B");
  });

  test("a late view older than an archive does not bring the item back", async () => {
    const { store } = await started();
    const issue = store.index.ws.issues[7]!;
    store.apply({ removed: [{ id: issue.id, version: issue.version + 1 }] });
    store.apply({ issues: [{ ...issue, version: issue.version }] });
    expect(store.index.issue.get(issue.id)).toBeUndefined();
    store.apply({ issues: [{ ...issue, title: "unarchived", version: issue.version + 2 }] });
    expect(store.index.issue.get(issue.id)!.title).toBe("unarchived");
  });

  test("a change made while the first snapshot loads is not lost", async () => {
    const server = new MockServer();
    let release = () => {};
    const gate = new Promise<void>((r) => {
      release = r;
    });
    let held = false;
    const slowDecisions = {
      bootstrap: () => server.bootstrap(),
      events: (l: Parameters<MockServer["events"]>[0]) => server.events(l),
      batch: async (c: Parameters<MockServer["batch"]>[0]) => {
        if (c.some((x) => x.params.view === "decisions")) {
          held = true;
          await gate;
        }
        return server.batch(c);
      },
    };
    const store = new Store(createRpcSource(slowDecisions));
    const issue = [...server.db.items.values()].find((i) => i.kind === "issue")!;
    const starting = store.start();
    for (let k = 0; k < 40 && !held; k++) await Bun.sleep(2);
    await Bun.sleep(20);
    await call(server, "obj_update", { item: issue.id, set: { title: "changed during startup" } });
    release();
    await starting;
    for (let k = 0; k < 40 && store.index.issue.get(issue.id)?.title !== "changed during startup"; k++) await Bun.sleep(5);
    expect(store.index.issue.get(issue.id)!.title).toBe("changed during startup");
  });

  test("milestones and updates are read per item, as obj-core requires", async () => {
    const server = new MockServer();
    await expect(call(server, "obj_records", { type: "milestone" })).rejects.toThrow();
    const store = new Store(createRpcSource(server));
    await store.start();
    expect(store.index.ws.milestones.length).toBe(server.db.milestones.length);
    expect(store.index.ws.updates.length).toBe(server.db.updates.length);
  });

  test("a stale archive does not remove an item that was unarchived since", async () => {
    const { store } = await started();
    const issue = store.index.ws.issues[8]!;
    store.apply({ issues: [{ ...issue, version: issue.version + 3 }] });
    store.apply({ removed: [{ id: issue.id, version: issue.version + 1 }] });
    expect(store.index.issue.get(issue.id)).toBeDefined();
  });

  test("projects get the same version and archive checks as issues", async () => {
    const { store } = await started();
    const p = store.index.ws.projects[1]!;
    store.apply({ workspace: { projects: [{ ...p, name: "newer", version: p.version + 2 }] } });
    store.apply({ workspace: { projects: [{ ...p, name: "older", version: p.version + 1 }] } });
    expect(store.index.project.get(p.id)!.name).toBe("newer");
    store.apply({ removed: [{ id: p.id, version: p.version + 3 }] });
    store.apply({ workspace: { projects: [{ ...p, name: "late", version: p.version + 2 }] } });
    expect(store.index.project.get(p.id)).toBeUndefined();
  });

  test("the first load waits for the event stream to open", async () => {
    const server = new MockServer();
    let open: (e: { type: "open" }) => void = () => {};
    let loadedAt = 0;
    let openedAt = 0;
    const lateStream = {
      bootstrap: () => {
        loadedAt ||= performance.now();
        return server.bootstrap();
      },
      batch: (c: Parameters<MockServer["batch"]>[0]) => server.batch(c),
      events: (l: Parameters<MockServer["events"]>[0]) => {
        open = l;
        setTimeout(() => {
          openedAt = performance.now();
          open({ type: "open" });
        }, 30);
        return () => {};
      },
    };
    const store = new Store(createRpcSource(lateStream));
    await store.start();
    expect(openedAt).toBeGreaterThan(0);
    expect(loadedAt).toBeGreaterThanOrEqual(openedAt);
  });

  test("a stream that opens during a slow first load still catches up", async () => {
    const server = new MockServer();
    let listener: Parameters<MockServer["events"]>[0] = () => {};
    let release = () => {};
    const gate = new Promise<void>((r) => {
      release = r;
    });
    let held = false;
    const flaky = {
      bootstrap: () => server.bootstrap(),
      batch: async (c: Parameters<MockServer["batch"]>[0]) => {
        if (c.some((x) => x.params.view === "decisions") && !held) {
          held = true;
          await gate;
        }
        return server.batch(c);
      },
      events: (l: Parameters<MockServer["events"]>[0]) => {
        listener = l;
        queueMicrotask(() => l({ type: "closed" }));
        return () => {};
      },
    };
    const store = new Store(createRpcSource(flaky));
    const issue = [...server.db.items.values()].find((i) => i.kind === "issue")!;
    const starting = store.start();
    for (let k = 0; k < 40 && !held; k++) await Bun.sleep(2);
    await Bun.sleep(20);
    server.db.items.get(issue.id)!.title = "changed before the stream opened";
    listener({ type: "open" });
    release();
    await starting;
    for (let k = 0; k < 40 && store.index.issue.get(issue.id)?.title !== "changed before the stream opened"; k++) await Bun.sleep(5);
    expect(store.index.issue.get(issue.id)!.title).toBe("changed before the stream opened");
  });

  test("a blocked issue knows the short ids that block it", async () => {
    const { store, server } = await started();
    const blocked = store.index.ws.issues.filter((i) => i.blocked);
    expect(blocked.length).toBeGreaterThan(0);
    for (const i of blocked) {
      const expected = server.db.relations.filter((r) => r.type === "blocks" && r.to === i.id).map((r) => server.db.items.get(r.from)!.short_id);
      expect(i.blockedBy?.sort()).toEqual(expected.sort());
    }
    const free = store.index.ws.issues.find((i) => !i.blocked && i.stateId === "todo")!;
    const blocker = store.index.ws.issues.find((i) => i.stateId === "in_progress")!;
    await store.mutate({ op: "relation.create", fromId: blocker.id, toId: free.id, type: "blocks" });
    expect(store.index.issue.get(free.id)!.blockedBy).toEqual([blocker.key]);
  });

  test("the stream keeps obj, obj_inbox and obj_chat frames", async () => {
    const { isObjFrame } = await import("../src/data/http-transport");
    expect(["obj", "obj_inbox", "obj_chat", "presence"].map((type) => isObjFrame({ type }))).toEqual([true, true, true, false]);
  });

  test("an older detail read never replaces a newer one", async () => {
    const server = new MockServer();
    const source = createRpcSource(server);
    const store = new Store(source);
    await store.start();
    const id = store.index.ws.issues[0]!.id;
    const real = source.detail.bind(source);
    let first = true;
    source.detail = async (x) => {
      const d = await real(x);
      if (first) {
        first = false;
        await Bun.sleep(40);
        return { ...d, comments: [] };
      }
      return { ...d, comments: [{ id: "cmt_newest" } as never] };
    };
    await Promise.all([store.loadDetail(id), store.loadDetail(id)]);
    expect(store.detail(id)!.comments.map((c) => c.id)).toEqual(["cmt_newest"]);
  });

  test("an older decision context read never replaces a newer one", async () => {
    const server = new MockServer();
    const source = createRpcSource(server);
    const store = new Store(source);
    await store.start();
    const id = store.index.ws.issues[0]!.id;
    const real = source.context.bind(source);
    let first = true;
    source.context = async (x) => {
      const c = await real(x);
      if (first) {
        first = false;
        await Bun.sleep(40);
        return { ...c, question: { text: "stale", kind: "state", by: null, at: null } };
      }
      return { ...c, question: { text: "fresh", kind: "state", by: null, at: null } };
    };
    const a = store.loadContext(id);
    const b = store.loadContext(id);
    await Promise.all([a, b]);
    expect(store.context(id)!.question!.text).toBe("fresh");
  });

  test("a chat message that streams in during a history read is kept", async () => {
    const server = new MockServer();
    const source = createRpcSource(server);
    const store = new Store(source);
    await store.start();
    source.chatMessages = async () => {
      await Bun.sleep(20);
      return { messages: [{ seq: 1, from: "chat", by: "x", text: "one", at: "t" }], state: "ready" };
    };
    const loading = store.loadChat("chat_1");
    store.receive({ kind: "chat", chat: "chat_1", message: { seq: 2, from: "human", by: "me", text: "two", at: "t" } });
    await loading;
    expect(store.chatMessages("chat_1").map((m) => m.seq)).toEqual([1, 2]);
  });

  test("a reconnect refreshes open decision contexts", async () => {
    const server = new MockServer();
    const store = new Store(createRpcSource(server));
    await store.start();
    const issue = store.index.ws.issues.find((i) => i.title.startsWith("Pick the hosted"))!;
    await store.loadContext(issue.id);
    server.db.comments.push({
      id: "cmt_x",
      item: issue.id,
      author: "mb_1",
      kind: "comment",
      body: "use hosted only",
      reply_to: null,
      created_at: "2026-12-09T11:00:00.000Z",
      edited_at: null,
      deleted_at: null,
    });
    store.receive({ kind: "status", open: false });
    store.receive({ kind: "status", open: true });
    for (let k = 0; k < 40 && store.context(issue.id)?.question?.kind === "question"; k++) await Bun.sleep(5);
    expect(store.context(issue.id)!.question!.kind).not.toBe("question");
  });

  test("an ask the agent cannot receive fails with the reason", async () => {
    const { store } = await started();
    const issue = store.index.ws.issues.find((i) => i.title.startsWith("Run multi-machine conformance"))!;
    await expect(store.mutate({ op: "agent.ask", issueId: issue.id, text: "status?" })).rejects.toThrow("cannot be reached");
  });

  test("wakes and asks go to the worker that handed back, not its parent", async () => {
    const server = new MockServer({ wakeMs: 5, replyMs: 5 });
    const item = [...server.db.items.values()].find((i) => i.title.startsWith("Objectives data model"))!;
    const worker = item.agent!;
    const parent = server.db.parents.get(worker)!;
    await call(server, "obj_update", { item: item.id, set: { agent: parent } });
    const ctx = await call<{ agent: { principal: { id: string } } }>(server, "obj_context", { item: item.id });
    expect(ctx.agent.principal.id).toBe(worker);
  });

  test("an implicit wake of an agent that cannot wake never starts a fresh lane", async () => {
    const server = new MockServer({ wakeMs: 5 });
    const item = [...server.db.items.values()].find((i) => i.title.startsWith("Run multi-machine conformance"))!;
    const before = item.agent;
    await call(server, "obj_put", { type: "comment", item: item.id, body: `@mesh-dns are you there?` });
    await Bun.sleep(30);
    expect(server.db.items.get(item.id)!.agent).toBe(before);
    expect(server.db.notifications.at(-1)!.summary).toBe("needs a fresh lane");
    const explicit = await call<{ outcome: string }>(server, "obj_wake", { item: item.id });
    expect(explicit.outcome).toBe("fresh");
  });

  test("other members see only who started a chat and when; an ended chat stays quiet", async () => {
    const server = new MockServer({ chatStartMs: 5, replyMs: 5 });
    const item = [...server.db.items.values()].find((i) => i.title.startsWith("Pick the hosted"))!;
    const chat = await call<{ id: string }>(server, "obj_chat_start", { item: item.id });
    await call(server, "obj_chat_send", { chat: chat.id, text: "hi" });
    await call(server, "obj_chat_end", { chat: chat.id });
    await Bun.sleep(30);
    expect(server.db.chats[0]!.state).toBe("ended");
    const asOwner = await call<{ messages: unknown[] }>(server, "obj_chat_messages", { chat: chat.id });
    expect(asOwner.messages.length).toBe(1);
    server.db.me = "mb_2";
    for (const s of server.db.spaces) for (const m of s.members ?? []) if (m.principal === "mb_2") m.role = "member";
    const seen = await call<{ chats: Record<string, unknown>[] }>(server, "obj_chats", { item: item.id });
    expect(Object.keys(seen.chats[0]!).sort()).toEqual(["created_at", "ended_at", "id", "item", "started_by", "state"]);
    await expect(call(server, "obj_chat_messages", { chat: chat.id })).rejects.toThrow("Not found");
  });
});

describe("against a minimal implementation", () => {
  /** a server with only the core methods: no context, chat, ask, wake or cycles */
  function minimal(server: MockServer) {
    const gone = new Set(["obj_context", "obj_chat_start", "obj_chat_send", "obj_chat_messages", "obj_chat_end", "obj_chats", "obj_ask", "obj_wake"]);
    return {
      bootstrap: () => server.bootstrap(),
      events: (l: Parameters<MockServer["events"]>[0]) => server.events(l),
      batch: async (c: Parameters<MockServer["batch"]>[0]) => {
        const out = await server.batch(c);
        return c.map((x, k) =>
          gone.has(x.method)
            ? { error: { code: -32601, message: `Unknown method ${x.method}.` } }
            : x.method === "obj_records" && x.params.type === "cycle"
              ? { error: { code: -32602, message: "obj_records type cycle is not served." } }
              : out[k]!,
        );
      },
    };
  }

  test("the optional parts drop out, and a decision still gets its context from the core methods", async () => {
    const server = new MockServer();
    const store = new Store(createRpcSource(minimal(server)));
    await store.start();
    expect(store.index.caps.has("objectives.cycles")).toBe(false);
    expect(store.index.ws.cycles).toEqual([]);
    const issue = store.index.ws.issues.find((i) => i.title.startsWith("Objectives data model"))!;
    await store.loadContext(issue.id);
    const ctx = store.context(issue.id)!;
    expect(store.index.caps.has("objectives.context")).toBe(false);
    expect(ctx.prs.length).toBe(1);
    expect(ctx.related.length).toBeGreaterThan(0);
    expect(ctx.agent?.id).toBe(issue.agentId!);
    await expect(store.mutate({ op: "agent.wake", issueId: issue.id })).rejects.toThrow("Unknown method");
    expect(store.index.caps.has("objectives.wake")).toBe(false);
  });

  test("the http transport talks to another origin with a bearer and no cookies", async () => {
    const seen: { url: string; init: RequestInit }[] = [];
    const fake = (async (url: string, init: RequestInit) => {
      seen.push({ url, init });
      return Response.json(url.includes("bootstrap") ? { me: { id: "mb_1" } } : [{ jsonrpc: "2.0", id: 1, result: { ok: true } }]);
    }) as unknown as typeof fetch;
    const g = globalThis as { location?: unknown };
    const had = g.location;
    g.location = { href: "https://app.example/", origin: "https://app.example" };
    try {
      const { httpTransport } = await import("../src/data/http-transport");
      const t = httpTransport({ base: "https://tracker.example/api/", token: "tok", fetch: fake });
      await t.bootstrap();
      await call(t, "obj_items", {});
      expect(seen.map((x) => x.url)).toEqual(["https://tracker.example/api/v1/obj/bootstrap", "https://tracker.example/api/v1/obj/rpc"]);
      for (const x of seen) {
        expect((x.init.headers as Record<string, string>).authorization).toBe("Bearer tok");
        expect(x.init.credentials).toBe("omit");
      }
      seen.length = 0;
      const local = httpTransport({ token: "tok", fetch: fake });
      await local.bootstrap();
      expect(seen[0]!.init.credentials).toBe("same-origin");
    } finally {
      g.location = had;
    }
  });
});

describe("pluggable review fixes", () => {
  const wrap = (
    server: MockServer,
    batch?: (c: Parameters<MockServer["batch"]>[0], real: MockServer["batch"]) => ReturnType<MockServer["batch"]>,
    events?: MockServer["events"],
  ) => ({
    bootstrap: () => server.bootstrap(),
    events: events ?? ((l: Parameters<MockServer["events"]>[0]) => server.events(l)),
    batch: (c: Parameters<MockServer["batch"]>[0]) => (batch ? batch(c, server.batch.bind(server)) : server.batch(c)),
  });

  const withoutSnapshots =
    (server: MockServer): MockServer["events"] =>
    (listener) =>
      server.events((e) => {
        if (e.type !== "obj") return listener(e);
        const { item: _drop, ...frame } = e;
        listener(frame);
      });

  test("a later stream frame cannot skip a failed lookup in the same space", async () => {
    const server = new MockServer();
    const space = server.db.spaces[0]!;
    const after = space.seq;
    const cursors: unknown[] = [];
    let attempts = 0;
    let first = "";
    const transport = wrap(
      server,
      async (calls, real) => {
        const out = await real(calls);
        for (const [k, c] of calls.entries()) {
          if (c.method === "obj_events" && c.params.space === space.address) cursors.push(c.params.after);
          if (c.method === "obj_get" && c.params.item === first && ++attempts === 1) out[k] = { error: { code: -32603, message: "hiccup" } };
        }
        return out;
      },
      withoutSnapshots(server),
    );
    const store = new Store(createRpcSource(transport, { pollMs: 10 }));
    await store.start();
    try {
      const issues = store.index.ws.issues.filter((i) => i.spaceId === space.id);
      first = issues[0]!.id;
      const second = issues[1]!.id;
      const titles = () => [first, second].map((id) => store.index.issue.get(id)?.title);
      const seen: (string | undefined)[][] = [];
      store.subscribe(() => seen.push(titles()));
      await server.batch([
        { method: "obj_update", params: { item: first, set: { title: "first change" } } },
        { method: "obj_update", params: { item: second, set: { title: "second change" } } },
      ]);
      for (let k = 0; k < 100 && (titles()[0] !== "first change" || titles()[1] !== "second change"); k++) await Bun.sleep(5);
      expect(titles()).toEqual(["first change", "second change"]);
      expect(seen.some(([a, b]) => b === "second change" && a !== "first change")).toBe(false);
      expect(cursors).toEqual([after]);
      expect(attempts).toBe(2);
    } finally {
      store.stop();
    }
  });

  test("replay retries a quiet space and catches frames arriving during a page read", async () => {
    const server = new MockServer();
    const space = server.db.spaces[0]!;
    const after = space.seq;
    const cursors: unknown[] = [];
    let first = "";
    let second = "";
    let attempts = 0;
    const transport = wrap(
      server,
      async (calls, real) => {
        const out = await real(calls);
        for (const [k, c] of calls.entries()) {
          if (c.method === "obj_get" && c.params.item === first && ++attempts <= 2) out[k] = { error: { code: -32603, message: "hiccup" } };
          if (c.method !== "obj_events" || c.params.space !== space.address) continue;
          cursors.push(c.params.after);
          if (cursors.length === 2) await call(server, "obj_update", { item: second, set: { title: "during replay" } });
        }
        return out;
      },
      withoutSnapshots(server),
    );
    const store = new Store(createRpcSource(transport, { pollMs: 10 }));
    await store.start();
    try {
      const issues = store.index.ws.issues.filter((i) => i.spaceId === space.id);
      first = issues[0]!.id;
      second = issues[1]!.id;
      const other = store.index.ws.issues.find((i) => i.spaceId !== space.id)!;
      await call(server, "obj_update", { item: first, set: { title: "retried" } });
      await call(server, "obj_update", { item: other.id, set: { title: "another space" } });
      for (let k = 0; k < 100 && store.index.issue.get(second)?.title !== "during replay"; k++) await Bun.sleep(5);
      expect(store.index.issue.get(other.id)?.title).toBe("another space");
      expect(store.index.issue.get(first)?.title).toBe("retried");
      expect(store.index.issue.get(second)?.title).toBe("during replay");
      expect(cursors).toEqual([after, after]);
    } finally {
      store.stop();
    }
  });

  test("a reconnect catches up a quiet space from its last applied sequence", async () => {
    const server = new MockServer();
    const space = server.db.spaces[0]!;
    const after = space.seq;
    const cursors: unknown[] = [];
    let send!: Parameters<MockServer["events"]>[0];
    const transport = wrap(
      server,
      (calls, real) => {
        for (const c of calls) if (c.method === "obj_events" && c.params.space === space.address) cursors.push(c.params.after);
        return real(calls);
      },
      (listener) => {
        send = listener;
        return () => {};
      },
    );
    const source = createRpcSource(transport);
    const issue = (await source.load()).issues.find((i) => i.spaceId === space.id)!;
    const titles: string[] = [];
    const off = source.subscribe((e) => {
      if (e.kind === "delta") for (const i of e.delta.issues ?? []) if (i.id === issue.id) titles.push(i.title);
    });
    try {
      await send({ type: "open" });
      await send({ type: "closed" });
      await call(server, "obj_update", { item: issue.id, set: { title: "offline change" } });
      await send({ type: "open" });
      expect(cursors).toEqual([after]);
      expect(titles).toEqual(["offline change"]);
    } finally {
      off();
    }
  });

  test("the first stream open resumes a failed poll without another frame", async () => {
    const server = new MockServer();
    const space = server.db.spaces[0]!;
    const after = space.seq;
    const cursors: unknown[] = [];
    let send!: Parameters<MockServer["events"]>[0];
    const transport = wrap(
      server,
      async (calls, real) => {
        const out = await real(calls);
        for (const [k, c] of calls.entries()) {
          if (c.method === "obj_events" && c.params.space === space.address) cursors.push(c.params.after);
          if (c.method === "obj_get" && c.params.item === issue.id && cursors.length === 1) out[k] = { error: { code: -32603, message: "unavailable" } };
        }
        return out;
      },
      (listener) => {
        send = listener;
        return () => {};
      },
    );
    const source = createRpcSource(transport, { pollMs: 2 });
    const issue = (await source.load()).issues.find((i) => i.spaceId === space.id)!;
    const titles: string[] = [];
    let polled!: () => void;
    const firstPoll = new Promise<void>((resolve) => (polled = resolve));
    const off = source.subscribe((e) => {
      if (e.kind !== "delta") return;
      if (e.delta.workspace?.notifications) polled();
      for (const i of e.delta.issues ?? []) if (i.id === issue.id) titles.push(i.title);
    });
    try {
      await call(server, "obj_update", { item: issue.id, set: { title: "before open" } });
      await send({ type: "closed" });
      await firstPoll;
      expect(titles).toEqual([]);
      await send({ type: "open" });
      expect(cursors).toEqual([after, after]);
      expect(titles).toEqual(["before open"]);
    } finally {
      off();
    }
  });

  test("a fresh space snapshot restores an unchanged item after not_found", async () => {
    const server = new MockServer();
    let missing = "";
    const transport = wrap(
      server,
      async (calls, real) => {
        const out = await real(calls);
        for (const [k, c] of calls.entries()) {
          if (c.method === "obj_get" && c.params.item === missing) out[k] = { error: { code: -32004, message: "Not found." } };
        }
        return out;
      },
      withoutSnapshots(server),
    );
    const store = new Store(createRpcSource(transport));
    await store.start();
    try {
      const space = server.db.spaces[0]!;
      const issue = store.index.ws.issues.find((i) => i.spaceId === space.id)!;
      missing = issue.id;
      await call(server, "obj_put", { type: "comment", item: issue.id, body: "same version" });
      for (let k = 0; k < 100 && store.index.issue.has(issue.id); k++) await Bun.sleep(5);
      expect(store.index.issue.has(issue.id)).toBe(false);
      store.apply({ issues: [issue] });
      expect(store.index.issue.has(issue.id)).toBe(false);
      server.db.spaces.shift();
      const other = server.db.spaces[0]!.address;
      const visible = () => store.index.ws.spaces.some((s) => s.id === space.id);
      await call(server, "obj_put", { type: "label", space: other, name: "lost" });
      for (let k = 0; k < 100 && visible(); k++) await Bun.sleep(5);
      expect(visible()).toBe(false);
      missing = "";
      server.db.spaces.push(space);
      await call(server, "obj_put", { type: "label", space: other, name: "regained" });
      for (let k = 0; k < 100 && !visible(); k++) await Bun.sleep(5);
      expect(visible()).toBe(true);
      expect(store.index.issue.get(issue.id)?.version).toBe(issue.version);
    } finally {
      store.stop();
    }
  });

  test("a project with unavailable status updates cannot block the recovery snapshot", async () => {
    const server = new MockServer();
    let project = "";
    let attempts = 0;
    const transport = wrap(server, async (calls, real) => {
      const out = await real(calls);
      for (const [k, c] of calls.entries()) {
        if (c.method !== "obj_records" || c.params.type !== "update" || c.params.item !== project) continue;
        attempts++;
        out[k] = { error: { code: -32603, message: "unavailable" } };
      }
      return out;
    });
    const store = new Store(createRpcSource(transport, { pollMs: 2 }));
    await store.start();
    try {
      const p = store.index.ws.projects[0]!;
      project = p.id;
      const issue = store.index.ws.issues.find((i) => i.spaceId === p.spaceId)!;
      await call(server, "obj_put", { type: "update", item: project, health: "off_track", body: "slipping" });
      await call(server, "obj_update", { item: issue.id, set: { title: "past the post" } });
      for (let k = 0; k < 100 && store.index.issue.get(issue.id)?.title !== "past the post"; k++) await Bun.sleep(5);
      expect(store.index.issue.get(issue.id)?.title).toBe("past the post");
      expect(attempts).toBe(6);
    } finally {
      store.stop();
    }
  });

  test("a resync removes missing items but keeps an item now visible in another space", async () => {
    const server = new MockServer();
    const space = server.db.spaces[0]!;
    const destination = server.db.spaces[1]!;
    let broken = "";
    let attempts = 0;
    const transport = wrap(
      server,
      async (calls, real) => {
        const out = await real(calls);
        for (const [k, c] of calls.entries()) {
          if (c.method !== "obj_get" || c.params.item !== broken) continue;
          attempts++;
          out[k] = { error: { code: -32603, message: "unavailable" } };
        }
        return out;
      },
      withoutSnapshots(server),
    );
    const store = new Store(createRpcSource(transport, { pollMs: 2 }));
    await store.start();
    try {
      const issues = store.index.ws.issues.filter((i) => i.spaceId === space.id);
      broken = issues[0]!.id;
      const archived = issues[1]!;
      const hidden = issues[2]!;
      const moved = issues[3]!;
      const deleted = store.index.ws.projects.find((p) => p.spaceId === space.id)!;
      const recovered = new Promise<void>((resolve) => {
        store.subscribe(() => {
          if (store.index.issue.get(broken)?.title === "from snapshot") resolve();
        });
      });
      await call(server, "obj_update", { item: broken, set: { title: "from snapshot" } });
      await call(server, "obj_update", { item: archived.id, set: { archived: true, title: "archived" } });
      await call(server, "obj_update", { item: hidden.id, set: { title: "leaving" } });
      server.db.items.get(hidden.id)!.space = "local/private";
      server.db.items.delete(deleted.id);
      server.db.items.get(moved.id)!.space = destination.address;
      await call(server, "obj_update", { item: moved.id, set: { title: "arrived" } });
      await recovered;
      expect(attempts).toBe(5);
      expect(store.index.issue.get(broken)?.title).toBe("from snapshot");
      expect(store.index.issue.get(moved.id)?.spaceId).toBe(destination.id);
      expect([archived, hidden].map((i) => store.index.issue.has(i.id))).toEqual([false, false]);
      expect(store.index.project.has(deleted.id)).toBe(false);
      store.apply({ issues: [archived, hidden], workspace: { projects: [deleted] } });
      expect(store.index.issue.has(archived.id)).toBe(false);
      expect(store.index.issue.has(hidden.id)).toBe(false);
      expect(store.index.project.has(deleted.id)).toBe(false);
    } finally {
      store.stop();
    }
  });

  for (const local of [false, true]) {
    test(`a persistent lookup failure triggers a fresh snapshot on the ${local ? "local poll" : "hub stream"}`, async () => {
      const server = new MockServer();
      const space = server.db.spaces[0]!;
      let broken = "";
      let attempts = 0;
      let failSnapshot = true;
      let skip = false;
      const cursors: unknown[] = [];
      const transport = wrap(
        server,
        async (calls, real) => {
          const out = await real(calls);
          for (const [k, c] of calls.entries()) {
            if (c.method === "obj_events" && c.params.space === space.address) cursors.push(c.params.after);
            if (c.method === "obj_get" && c.params.item === broken) {
              attempts++;
              out[k] = { error: { code: -32603, message: "unavailable" } };
            }
            if (attempts && failSnapshot && c.method === "obj_items" && c.params.space === space.address) {
              failSnapshot = false;
              out[k] = { error: { code: -32603, message: "snapshot unavailable" } };
            }
          }
          return out;
        },
        (listener) => {
          if (!local) return withoutSnapshots(server)((e) => !skip && listener(e));
          queueMicrotask(() => listener({ type: "closed" }));
          return () => {};
        },
      );
      const store = new Store(createRpcSource(transport, { pollMs: 2 }));
      await store.start();
      try {
        const issues = store.index.ws.issues.filter((i) => i.spaceId === space.id);
        broken = issues[0]!.id;
        const other = issues[1]!.id;
        await call(server, "obj_update", { item: broken, set: { title: "from snapshot" } });
        await call(server, "obj_update", { item: other, set: { title: "behind failure" } });
        for (let k = 0; k < 200 && store.index.issue.get(other)?.title !== "behind failure"; k++) await Bun.sleep(5);
        expect(store.index.issue.get(other)?.title).toBe("behind failure");
        expect(store.index.issue.get(broken)?.title).toBe("from snapshot");
        expect(attempts).toBe(5);
        expect(failSnapshot).toBe(false);
        const after = space.seq;
        skip = true;
        await call(server, "obj_update", { item: other, set: { title: "after snapshot" } });
        skip = false;
        await call(server, "obj_update", { item: issues[2]!.id, set: { title: "next frame" } });
        for (let k = 0; k < 100 && store.index.issue.get(other)?.title !== "after snapshot"; k++) await Bun.sleep(5);
        expect(store.index.issue.get(other)?.title).toBe("after snapshot");
        expect(cursors).toContain(after);
        expect(attempts).toBe(5);
      } finally {
        store.stop();
      }
    });

    test(`a missing item leaves the store and does not block later events on the ${local ? "local poll" : "hub stream"}`, async () => {
      const server = new MockServer();
      let missing = "";
      let attempts = 0;
      const transport = wrap(
        server,
        async (calls, real) => {
          const out = await real(calls);
          for (const [k, c] of calls.entries()) {
            if (c.method !== "obj_get" || c.params.item !== missing) continue;
            attempts++;
            out[k] = { error: { code: local ? -32004 : -32000, message: "Not found.", data: local ? { error: "not_found" } : { code: "not_found" } } };
          }
          return out;
        },
        local
          ? (listener) => {
              queueMicrotask(() => listener({ type: "closed" }));
              return () => {};
            }
          : withoutSnapshots(server),
      );
      const store = new Store(createRpcSource(transport, { pollMs: 10 }));
      await store.start();
      try {
        const issues = store.index.ws.issues.filter((i) => i.spaceId === server.db.spaces[0]!.id);
        missing = issues[0]!.id;
        const other = issues[1]!.id;
        await call(server, "obj_update", { item: missing, set: { title: "inaccessible" } });
        await call(server, "obj_update", { item: other, set: { title: "still visible" } });
        for (let k = 0; k < 100 && store.index.issue.get(other)?.title !== "still visible"; k++) await Bun.sleep(5);
        expect(store.index.issue.get(other)?.title).toBe("still visible");
        expect(store.index.issue.has(missing)).toBe(false);
        expect(attempts).toBe(1);
        const restored = missing;
        missing = "";
        await call(server, "obj_update", { item: restored, set: { title: "visible again" } });
        for (let k = 0; k < 100 && !store.index.issue.has(restored); k++) await Bun.sleep(5);
        expect(store.index.issue.get(restored)?.title).toBe("visible again");
      } finally {
        store.stop();
      }
    });
  }

  test("a bearer sends no CSRF token and opens no cookie stream; a session route on another origin gets its cookies", async () => {
    const seen: { url: string; init: RequestInit }[] = [];
    const fake = (async (url: string, init: RequestInit) => {
      seen.push({ url, init });
      return Response.json(url.includes("session") ? { csrf: "c" } : [{ jsonrpc: "2.0", id: 1, result: {} }]);
    }) as unknown as typeof fetch;
    const g = globalThis as { location?: unknown };
    const had = g.location;
    g.location = { href: "https://app.example/", origin: "https://app.example" };
    try {
      const { httpTransport } = await import("../src/data/http-transport");
      const bearer = httpTransport({ base: "https://t.example", token: "tok", csrf: "leak", session: "/s", events: "wss://t.example/ev", fetch: fake });
      await call(bearer, "obj_items", {});
      expect((seen.at(-1)!.init.headers as Record<string, string>)["x-csrf-token"]).toBeUndefined();
      expect(seen.some((x) => x.url === "/s")).toBe(false);
      const states: string[] = [];
      bearer.events((e) => states.push(e.type));
      await Bun.sleep(0);
      expect(states).toEqual(["closed"]);
      seen.length = 0;
      const cookie = httpTransport({ base: "https://t.example", session: "https://t.example/session", fetch: fake });
      await call(cookie, "obj_items", {});
      expect(seen[0]!.url).toBe("https://t.example/session");
      expect(seen[0]!.init.credentials).toBe("include");
      expect((seen[1]!.init.headers as Record<string, string>)["x-csrf-token"]).toBe("c");
    } finally {
      g.location = had;
    }
  });

  test("a failed or stale CSRF token is fetched again, once, when a call is refused for it", async () => {
    const tokens = [new Error("offline"), "c1", "c2"];
    let accepted = "c1";
    const fake = (async (url: string, init: RequestInit) => {
      if (url.includes("session")) {
        const next = tokens.shift();
        if (next instanceof Error) throw next;
        return Response.json({ csrf: next });
      }
      if ((init.headers as Record<string, string>)["x-csrf-token"] !== accepted) return Response.json({ error: "bad_csrf" }, { status: 403 });
      return Response.json([{ jsonrpc: "2.0", id: JSON.parse(String(init.body))[0].id, result: { ok: true } }]);
    }) as unknown as typeof fetch;
    const g = globalThis as { location?: unknown };
    const had = g.location;
    g.location = { href: "https://app.example/", origin: "https://app.example" };
    try {
      const { httpTransport } = await import("../src/data/http-transport");
      const t = httpTransport({ base: "https://app.example", session: "https://app.example/session", fetch: fake });
      expect(await call(t, "obj_items", {})).toEqual({ ok: true });
      accepted = "c2";
      expect(await call(t, "obj_items", {})).toEqual({ ok: true });
    } finally {
      g.location = had;
    }
  });

  test("without a stream, changes arrive by polling obj_events", async () => {
    const server = new MockServer();
    const quiet = wrap(server, undefined, (l) => {
      queueMicrotask(() => l({ type: "closed" }));
      return () => {};
    });
    const store = new Store(createRpcSource(quiet, { pollMs: 20 }));
    await store.start();
    const issue = store.index.ws.issues[3]!;
    await call(server, "obj_update", { item: issue.id, set: { title: "seen by polling" } });
    for (let k = 0; k < 50 && store.index.issue.get(issue.id)!.title !== "seen by polling"; k++) await Bun.sleep(10);
    expect(store.index.issue.get(issue.id)!.title).toBe("seen by polling");
    store.stop();
  });

  test("an unavailable answer or a failing space does not take a capability away", async () => {
    const server = new MockServer();
    let n = 0;
    const flaky = wrap(server, async (c, real) => {
      const out = await real(c);
      return c.map((x, k) =>
        x.method === "obj_chat_start"
          ? { error: { code: -32010, message: "The bridge is down.", data: { error: "unavailable" } } }
          : x.method === "obj_records" && x.params.type === "cycle" && n++ === 0
            ? { error: { code: -32029, message: "Slow down.", data: { error: "rate_limited" } } }
            : out[k]!,
      );
    });
    const store = new Store(createRpcSource(flaky));
    await store.start();
    expect(store.index.caps.has("objectives.cycles")).toBe(true);
    expect(store.index.ws.cycles.length).toBeGreaterThan(0);
    await expect(store.source.chatStart(store.index.ws.issues[0]!.id)).rejects.toThrow("bridge is down");
    expect(store.index.caps.has("objectives.chat")).toBe(true);
  });

  test("a server without saved views loses the views capability on first use", async () => {
    const server = new MockServer();
    const noViews = wrap(server, async (c, real) => {
      const out = await real(c);
      return c.map((x, k) => (x.params.type === "view" ? { error: { code: -32602, message: "obj_put type view is not served." } } : out[k]!));
    });
    const store = new Store(createRpcSource(noViews));
    await store.start();
    await expect(
      store.mutate({
        op: "view.save",
        view: { name: "v", spaceId: null, shared: false, layout: "list", filter: null, group: "state", sort: [], showCompleted: "all" },
      }),
    ).rejects.toThrow();
    expect(store.index.caps.has("objectives.views")).toBe(false);
  });

  test("the fallback context follows C2.1: open questions only, the status or state next, and no guessed target", async () => {
    const server = new MockServer();
    const gone = new Set(["obj_context"]);
    const core = wrap(server, async (c, real) => {
      const out = await real(c);
      return c.map((x, k) => (gone.has(x.method) ? { error: { code: -32601, message: "Unknown method." } } : out[k]!));
    });
    const store = new Store(createRpcSource(core));
    await store.start();
    const p95 = store.index.ws.issues.find((i) => i.title.startsWith("p95 regression"))!;
    await store.loadContext(p95.id);
    expect(store.context(p95.id)!.question).toMatchObject({ kind: "status", text: "bench done, waiting on bench box access" });
    expect(store.context(p95.id)!.agent!.wakeable).toBe("sleeping");
    const nightly = store.index.ws.issues.find((i) => i.title.startsWith("Run multi-machine conformance"))!;
    await store.loadContext(nightly.id);
    expect(store.context(nightly.id)!.agent!.wakeable).toBe("sleeping");
    const item = [...server.db.items.values()].find((i) => i.id === p95.id)!;
    const other = [...server.db.principals.values()].find((x) => x.kind === "agent" && x.id !== item.agent)!;
    item.last_agent = other.id;
    await store.loadContext(p95.id);
    expect(store.context(p95.id)!.agent).toBeNull();
  });

  test("polling also brings chat messages and the inbox, and retries an event it could not apply", async () => {
    const server = new MockServer({ chatStartMs: 5, replyMs: 5 });
    let fail = 0;
    const quiet = wrap(
      server,
      async (c, real) => {
        if (fail > 0 && c.some((x) => x.method === "obj_get")) {
          fail--;
          return c.map(() => ({ error: { code: -32603, message: "hiccup" } }));
        }
        return real(c);
      },
      (l) => {
        queueMicrotask(() => l({ type: "closed" }));
        return () => {};
      },
    );
    const store = new Store(createRpcSource(quiet, { pollMs: 20 }));
    await store.start();
    const issue = store.index.ws.issues.find((i) => i.title.startsWith("Pick the hosted"))!;
    const chat = await store.source.chatStart(issue.id);
    await call(server, "obj_chat_send", { chat: chat.id, text: "hello" });
    await call(server, "obj_inbox_mark", { all: true, read: true });
    fail = 1;
    await call(server, "obj_update", { item: issue.id, set: { title: "after a hiccup" } });
    for (
      let k = 0;
      k < 60 && (store.chatMessages(chat.id).length < 3 || store.index.issue.get(issue.id)!.title !== "after a hiccup" || store.index.ws.unread !== 0);
      k++
    )
      await Bun.sleep(10);
    expect(
      store
        .chatMessages(chat.id)
        .map((m) => m.from)
        .sort(),
    ).toEqual(["chat", "chat", "human"]);
    expect(store.index.ws.unread).toBe(0);
    expect(store.index.issue.get(issue.id)!.title).toBe("after a hiccup");
    store.stop();
  });

  test("a server that names the error kind in data.code, as the reference server does, is understood", async () => {
    const server = new MockServer();
    const core = wrap(server, async (c, real) => {
      const out = await real(c);
      return c.map((x, k) => (x.method === "obj_wake" ? { error: { code: -32000, message: "nope", data: { code: "method_not_found" } } } : out[k]!));
    });
    const store = new Store(createRpcSource(core));
    await store.start();
    await expect(store.mutate({ op: "agent.wake", issueId: store.index.ws.issues[0]!.id })).rejects.toThrow();
    expect(store.index.caps.has("objectives.wake")).toBe(false);
  });
  test("label toggles from two members on one issue both land", async () => {
    const server = new MockServer();
    let raced = false;
    const racy = wrap(server, async (c, real) => {
      const write = c.find((x) => x.method === "obj_update" && (x.params.set as { labels?: unknown }).labels);
      if (write && !raced) {
        raced = true;
        const other = server.db.spaces[0]!.labels[1]!.id;
        await call(server, "obj_update", { item: write.params.item, set: { labels: [other] } });
      }
      return real(c);
    });
    const store = new Store(createRpcSource(racy));
    await store.start();
    const space = store.index.ws.spaces[0]!;
    const issue = store.index.ws.issues.find((i) => i.spaceId === space.id && i.labelIds.length === 0)!;
    const mine = server.db.spaces[0]!.labels[0]!.id;
    const other = server.db.spaces[0]!.labels[1]!.id;
    await store.mutate({ op: "issue.update", ids: [issue.id], patch: { labelToggle: { id: mine, on: true } } });
    expect(raced).toBe(true);
    expect([...server.db.items.get(issue.id)!.labels].sort()).toEqual([mine, other].sort());
    expect([...store.index.issue.get(issue.id)!.labelIds].sort()).toEqual([mine, other].sort());
    await store.mutate({ op: "issue.update", ids: [issue.id], patch: { labelToggle: { id: other, on: false } } });
    expect(server.db.items.get(issue.id)!.labels).toEqual([mine]);
  });

  test("a view saved in a space is still listed after a reload, beside the cross-space ones", async () => {
    const { store } = await started();
    const space = store.index.ws.spaces[1]!;
    const before = store.index.ws.views.length;
    const d = await store.mutate({
      op: "view.save",
      view: { name: "Space view", spaceId: space.id, shared: true, layout: "list", filter: null, group: "state", sort: [], showCompleted: "all" },
    });
    await store.reload();
    expect(store.index.ws.views.length).toBe(before + 1);
    expect(store.index.ws.views.find((v) => v.id === d.id)?.spaceId).toBe(space.id);
  });

  test("a saved filter on external entries matches by system and id", async () => {
    const { store } = await started();
    const ix = store.index;
    const issue = ix.ws.issues[2]!;
    store.apply({
      issues: [
        {
          ...issue,
          version: issue.version + 1,
          external: [
            { system: "key", id: "imp-1" },
            { system: "ledger", id: "4" },
          ],
        },
      ],
    });
    const ids = (f: WireFilter) => query(store.index, f).map((i) => i.id);
    expect(ids({ field: "external", op: "eq", value: "ledger:4" })).toEqual([issue.id]);
    expect(ids({ field: "external", op: "in", value: ["key:imp-1", "ledger:9"] })).toEqual([issue.id]);
    expect(ids({ field: "external", op: "has", value: "ledger" })).toEqual([issue.id]);
    expect(ids({ field: "external", op: "eq", value: "ledger:5" })).toEqual([]);
    expect(ids({ field: "external", op: "not_null" })).toContain(issue.id);
  });

  test("a saved filter on ext_key matches the item's import key", async () => {
    const { store } = await started();
    const issue = store.index.ws.issues[2]!;
    store.apply({ issues: [{ ...issue, version: issue.version + 1, external: [{ system: "key", id: "ledger:42" }] }] });
    const ids = (f: WireFilter) => query(store.index, f).map((i) => i.id);
    expect(ids({ field: "ext_key", op: "eq", value: "ledger:42" })).toEqual([issue.id]);
    expect(ids({ field: "ext_key", op: "in", value: ["ledger:41", "ledger:42"] })).toEqual([issue.id]);
    expect(ids({ field: "ext_key", op: "eq", value: "ledger:4" })).toEqual([]);
  });

  test("a saved filter for the import key me matches that key, not the signed-in member", async () => {
    const { store } = await started();
    const issue = store.index.ws.issues[2]!;
    store.apply({ issues: [{ ...issue, version: issue.version + 1, external: [{ system: "key", id: "me" }] }] });
    const ids = (f: WireFilter) => query(store.index, f).map((i) => i.id);
    expect(ids({ field: "ext_key", op: "eq", value: "me" })).toEqual([issue.id]);
    expect(ids({ field: "ext_key", op: "in", value: ["me"] })).toEqual([issue.id]);
    expect(ids({ field: "owner", op: "eq", value: "me" }).length).toBeGreaterThan(0);
  });

  test("a space the member gains while the app is open appears with its issues", async () => {
    const server = new MockServer();
    const hidden = server.db.spaces.splice(2, 1)[0]!;
    const { store } = { store: new Store(createRpcSource(server)) };
    await store.start();
    expect(store.index.ws.spaces.map((s) => s.key)).toEqual(["SCP", "HUB"]);
    server.db.spaces.push(hidden);
    await call(server, "obj_put", { type: "state", space: hidden.address, name: "Parked", category: "backlog" });
    for (let k = 0; k < 50 && store.index.ws.spaces.length < 3; k++) await Bun.sleep(10);
    expect(store.index.ws.spaces.map((s) => s.key)).toEqual(["SCP", "HUB", "WEB"]);
    expect(store.index.ws.issues.some((i) => i.spaceId === hidden.id)).toBe(true);
  });

  test("a space the member gains while the app is open brings its cycles, milestones and status updates", async () => {
    const server = new MockServer();
    const projectSpace = (id: string) => server.db.items.get(id)?.space;
    const k = server.db.spaces.findIndex((s) => server.db.milestones.some((m) => projectSpace(m.project) === s.address));
    const hidden = server.db.spaces.splice(k, 1)[0]!;
    const store = new Store(createRpcSource(server));
    await store.start();
    expect(store.index.ws.cycles.some((c) => c.spaceId === hidden.id)).toBe(false);
    server.db.spaces.push(hidden);
    await call(server, "obj_put", { type: "state", space: server.db.spaces[0]!.address, name: "Parked", category: "backlog" });
    for (let n = 0; n < 50 && !store.index.ws.spaces.some((s) => s.id === hidden.id); n++) await Bun.sleep(10);
    const ws = store.index.ws;
    const projects = new Set(ws.projects.filter((p) => p.spaceId === hidden.id).map((p) => p.id));
    expect(ws.cycles.filter((c) => c.spaceId === hidden.id).length).toBe(server.db.cycles.filter((c) => c.space === hidden.address).length);
    expect(ws.milestones.filter((m) => projects.has(m.projectId)).length).toBe(
      server.db.milestones.filter((m) => projectSpace(m.project) === hidden.address).length,
    );
    expect(ws.updates.filter((u) => projects.has(u.targetId)).length).toBe(server.db.updates.filter((u) => projects.has(u.item)).length);
    expect(ws.milestones.some((m) => projects.has(m.projectId))).toBe(true);
  });

  test("a space whose first snapshot failed is loaded again on the next reconciliation", async () => {
    const server = new MockServer();
    const hidden = server.db.spaces.splice(2, 1)[0]!;
    let failed = 0;
    const flaky = wrap(server, async (c, real) => {
      const out = await real(c);
      return c.map((x, k) =>
        x.method === "obj_items" && x.params.space === hidden.address && failed++ === 0
          ? { error: { code: -32010, message: "The hub is busy.", data: { error: "unavailable" } } }
          : out[k]!,
      );
    });
    const store = new Store(createRpcSource(flaky, { spacesMs: 20 }));
    await store.start();
    server.db.spaces.push(hidden);
    const has = () => store.index.ws.issues.some((i) => i.spaceId === hidden.id);
    for (let n = 0; n < 60 && !has(); n++) await Bun.sleep(10);
    expect(failed).toBeGreaterThan(1);
    expect(has()).toBe(true);
    store.stop();
  });

  test("a blocked issue names a blocker its relations list on a later page", async () => {
    const server = new MockServer();
    const blocked = [...server.db.items.values()].find((i) => server.db.relations.some((r) => r.type === "blocks" && r.to === i.id))!;
    const other = [...server.db.items.values()].find((i) => i.id !== blocked.id && i.kind === "issue" && i.space === blocked.space)!;
    await call(server, "obj_put", { type: "relation", item: blocked.id, to: other.id, relation: "related" });
    const paged = wrap(server, async (c, real) => {
      const out = await real(c);
      return c.map((x, k) => {
        const r = out[k]! as { result?: { records: { relation: string }[]; cursor: string | null } };
        if (x.method !== "obj_records" || x.params.type !== "relation" || !r.result) return out[k]!;
        const list = [...r.result.records].sort((a, b) => Number(a.relation === "blocked_by") - Number(b.relation === "blocked_by"));
        const at = Number(x.params.cursor ?? 0);
        return { result: { ...r.result, records: list.slice(at, at + 1), cursor: at + 1 < list.length ? String(at + 1) : null } };
      });
    });
    const store = new Store(createRpcSource(paged));
    await store.start();
    const expected = server.db.relations.filter((r) => r.type === "blocks" && r.to === blocked.id).map((r) => server.db.items.get(r.from)!.short_id);
    expect(store.index.issue.get(blocked.id)!.blockedBy?.sort()).toEqual(expected.sort());
  });

  test("an archived saved view stays out of the list on load and on reconciliation", async () => {
    const server = new MockServer();
    const archived = { ...server.db.views[0]!, id: "viw_archived", name: "Gone", owner: server.db.me, archived_at: "2026-12-01T00:00:00Z" };
    const withArchived = {
      ...wrap(server, async (c, real) => {
        const out = await real(c);
        return c.map((x, k) => {
          const r = out[k]! as { result?: { records: unknown[] } };
          if (x.method !== "obj_records" || x.params.type !== "view" || !r.result) return out[k]!;
          return { result: { ...r.result, records: [...r.result.records, { ...archived, space: x.params.space ?? null }] } };
        });
      }),
      bootstrap: async () => {
        const boot = await server.bootstrap();
        return { ...boot, views: [...boot.views, { ...archived, space: null }] };
      },
    };
    const store = new Store(createRpcSource(withArchived));
    await store.start();
    expect(store.index.ws.views.some((v) => v.id === archived.id)).toBe(false);
    const hidden = server.db.spaces.splice(2, 1)[0]!;
    server.db.spaces.push(hidden);
    await call(server, "obj_put", { type: "state", space: server.db.spaces[0]!.address, name: "Parked", category: "backlog" });
    await Bun.sleep(100);
    expect(store.index.ws.views.some((v) => v.id === archived.id)).toBe(false);
    await store.reload();
    expect(store.index.ws.views.some((v) => v.id === archived.id)).toBe(false);
  });

  test("an open stream still drops a space the member lost, though no event says so", async () => {
    const server = new MockServer();
    const store = new Store(createRpcSource(server, { spacesMs: 20 }));
    await store.start();
    const lost = server.db.spaces[0]!;
    expect(store.index.ws.issues.some((i) => i.spaceId === lost.id)).toBe(true);
    server.db.spaces.splice(0, 1);
    for (let n = 0; n < 60 && store.index.ws.spaces.some((s) => s.id === lost.id); n++) await Bun.sleep(10);
    expect(store.index.ws.spaces.some((s) => s.id === lost.id)).toBe(false);
    expect(store.index.ws.issues.some((i) => i.spaceId === lost.id)).toBe(false);
    store.stop();
  });

  test("a server whose objPageMax is below the default page still loads, every listing asking within it", async () => {
    const server = new MockServer();
    const over: string[] = [];
    const small = {
      bootstrap: async () => ({ ...(await server.bootstrap()), limits: { objPageMax: 20, objBatchOps: 100, objFilterNodes: 64 } }),
      events: (l: Parameters<MockServer["events"]>[0]) => server.events(l),
      batch: (c: Parameters<MockServer["batch"]>[0]) => {
        const paged = ["obj_items", "obj_records", "obj_inbox"];
        const bad = c.map((x) => paged.includes(x.method) && !(typeof x.params.limit === "number" && x.params.limit <= 20));
        for (const [n, x] of c.entries()) if (bad[n]) over.push(`${x.method} ${String(x.params.type ?? "")}`);
        return server
          .batch(c)
          .then((rs) => rs.map((r, n) => (bad[n] ? { error: { code: -32602, message: "limit is 1 to 20", data: { code: "invalid_params" } } } : r)));
      },
    };
    const store = new Store(createRpcSource(small));
    await store.start();
    expect(over).toEqual([]);
    expect(store.index.ws.milestones.length).toBe(server.db.milestones.length);
    expect(store.index.ws.updates.length).toBe(server.db.updates.length);
    await store.loadDetail(store.index.ws.issues[0]!.id);
    expect(over).toEqual([]);
  });

  test("polling drops a space the member lost and keeps following the others", async () => {
    const server = new MockServer();
    const quiet = wrap(server, undefined, (l) => {
      queueMicrotask(() => l({ type: "closed" }));
      return () => {};
    });
    const store = new Store(createRpcSource(quiet, { pollMs: 20 }));
    await store.start();
    const lost = server.db.spaces[0]!;
    server.db.spaces.splice(0, 1);
    const issue = store.index.ws.issues.find((i) => i.spaceId === server.db.spaces[1]!.id)!;
    await call(server, "obj_update", { item: issue.id, set: { title: "seen past a lost space" } });
    for (let k = 0; k < 60 && store.index.issue.get(issue.id)!.title !== "seen past a lost space"; k++) await Bun.sleep(10);
    expect(store.index.issue.get(issue.id)!.title).toBe("seen past a lost space");
    expect(store.index.ws.spaces.some((s) => s.id === lost.id)).toBe(false);
    expect(store.index.ws.issues.some((i) => i.spaceId === lost.id)).toBe(false);
    store.stop();
  });

  test("chat reads follow the server's next past a held turn and read every page", async () => {
    const server = new MockServer();
    const msg = (seq: number) => ({ seq, from: "chat" as const, by: "x", text: `m${seq}`, at: "t" });
    const asked: number[] = [];
    let released = false;
    const paged = wrap(server, async (c, real) => {
      const out = await real(c);
      return c.map((x, k) => {
        if (x.method !== "obj_chat_messages") return out[k]!;
        const after = Number(x.params.after ?? 0);
        asked.push(after);
        const all = [...Array.from({ length: 10 }, (_, n) => msg(n + 1)), ...(released ? [msg(11)] : []), msg(12)];
        const page = all.filter((m) => m.seq > after).slice(0, 4);
        const shown = released ? page : page.filter((m) => m.seq < 11);
        return { result: { messages: page, next: shown.at(-1)?.seq ?? after, state: "ready" } };
      });
    });
    const store = new Store(createRpcSource(paged));
    await store.start();
    await store.loadChat("chat_x");
    expect(store.chatMessages("chat_x").map((m) => m.seq)).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12]);
    released = true;
    asked.length = 0;
    await store.loadChat("chat_x");
    expect(store.chatMessages("chat_x").map((m) => m.seq)).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
  });

  test("every listing asks for at most the server's objPageMax", async () => {
    const server = new MockServer({ issues: 120 });
    const limits: number[] = [];
    const boot = server.bootstrap.bind(server);
    const small = {
      ...wrap(server, async (c, real) => {
        for (const x of c) if (typeof x.params.limit === "number" && x.method !== "obj_events") limits.push(x.params.limit);
        return real(c);
      }),
      bootstrap: async () => ({ ...(await boot()), limits: { objPageMax: 50, objBatchOps: 100 } }),
    };
    const store = new Store(createRpcSource(small));
    await store.start();
    expect(limits.length).toBeGreaterThan(0);
    expect(Math.max(...limits)).toBe(50);
    expect(store.index.ws.issues.length).toBe(160);
  });
});
