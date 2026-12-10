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
});
