import { Database } from "bun:sqlite";
import { expect, mock, setSystemTime, test } from "bun:test";
import { join } from "node:path";
import { startRelay } from "./harness";
import { reviewObject, reviewPolicy, seedReviewMembers } from "./review-fixture";

test("the hosted guard probe recovers after inspection fails or rollback leaves a stale table", async () => {
  mock.module("cloudflare:workers", () => ({
    DurableObject: class {
      constructor(
        public ctx: DurableObjectState,
        public env: unknown,
      ) {}
    },
  }));
  const path = "../src/hub/object";
  const { OrgHub } = (await import(path)) as { OrgHub: new (ctx: unknown, env: unknown) => { fetch(request: Request): Promise<Response> } };
  const db = new Database(":memory:");
  const member = { id: "m", name: "M", role: "owner", since: 1 };
  const DB = { prepare: () => ({ bind: () => ({ all: () => ({ success: true, results: [member] }) }) }) };
  let fail = false;
  let rollback = true;
  let probes = 0;
  const instance = () => {
    const storage = {
      get: (key: string) => (key === "hub:org" ? "ada" : false),
      transactionSync: (run: () => unknown) => (rollback ? db.transaction(run)() : run()),
      sql: {
        exec(query: string, ...args: (string | number | null)[]) {
          if (query.startsWith("DROP TABLE IF EXISTS obj_review_probe")) probes++;
          if (fail && query.includes("sqlite_master") && query.includes("obj_review_probe")) throw new Error("inspection failed");
          const rows = db.query(query).all(...args);
          return { toArray: () => rows };
        },
      },
    };
    return new OrgHub({ storage, getWebSockets: () => [] }, { DB });
  };
  const bootstrap = async (hub: InstanceType<typeof OrgHub>) => {
    const headers = { "x-scp-obj-caller": JSON.stringify({ member: "mb_m", name: "M", role: "owner", scoped: false }) };
    const response = await hub.fetch(new Request("https://hub.internal/obj/bootstrap", { headers }));
    return ((await response.json()) as { capabilities: string[] }).capabilities;
  };
  try {
    const start = Date.now();
    const interval = 10 * 60_000;
    setSystemTime(start);
    expect(await bootstrap(instance())).toContain("objectives.reviews");
    db.run("INSERT INTO obj_review_policy (space, generation) VALUES ('', 1)");
    const guards = () => db.query("SELECT name FROM sqlite_master WHERE type = 'trigger' AND name GLOB 'obj_review_guard_v1_*'").all();
    fail = true;
    const hub = instance();
    expect(await bootstrap(hub)).not.toContain("objectives.reviews");
    expect(probes).toBe(2);
    setSystemTime(start + interval - 1);
    expect(await bootstrap(hub)).not.toContain("objectives.reviews");
    expect(probes).toBe(2);
    expect(guards()).toHaveLength(0);
    fail = false;
    rollback = false;
    setSystemTime(start + interval);
    expect(await bootstrap(hub)).not.toContain("objectives.reviews");
    const probe = () => db.query("SELECT name FROM sqlite_master WHERE name GLOB 'obj_review_probe*' ORDER BY name").all();
    expect(probe()).toEqual([{ name: "obj_review_probe" }, { name: "obj_review_probe_write" }]);
    rollback = true;
    setSystemTime(start + 2 * interval);
    expect(await bootstrap(hub)).toContain("objectives.reviews");
    expect(probe()).toEqual([]);
    expect(guards()).toHaveLength(3);
    const checked = probes;
    setSystemTime(start + 3 * interval);
    expect(await bootstrap(hub)).toContain("objectives.reviews");
    expect(probes).toBe(checked);
  } finally {
    setSystemTime();
    db.close();
  }
});

test("the same Durable Object recovers after the first review guard probe fails", async () => {
  const relay = await startRelay({ entry: join(import.meta.dir, "worker/obj-guards-entry.ts"), bindings: { FAIL_FIRST_PROBE: "1" } });
  try {
    await seedReviewMembers(relay.mf);
    const { hub, rpc } = await reviewObject(relay.mf);
    const bootstrap = async (query = "") => {
      const headers = { "x-scp-hub-org": "reviewco", "x-scp-obj-caller": JSON.stringify({ member: "mb_m", name: "M", role: "owner", scoped: false }) };
      const response = await hub.fetch(`https://hub.internal/obj/bootstrap${query}`, { headers });
      return ((await response.json()) as { capabilities: string[] }).capabilities;
    };
    expect(await bootstrap("?unblock")).not.toContain("objectives.reviews");
    expect(await bootstrap()).not.toContain("objectives.reviews");
    expect(await bootstrap("?advance")).toContain("objectives.reviews");
    const check = await hub.fetch("https://hub.internal/test/guards");
    expect(((await check.json()) as { guards: unknown[] }).guards).toHaveLength(3);
    expect(await rpc("obj_space_create", { slug: "work", key: "W" })).toHaveProperty("result");
    const item = (await rpc("obj_create", { space: "work", kind: "issue", title: "Work" })).result!.id;
    expect(await rpc("obj_reviews", { item })).toHaveProperty("result");
  } finally {
    await relay.dispose();
  }
}, 30_000);

test("Durable Object SQLite enforces hub review guards and rolls back transactionSync", async () => {
  const relay = await startRelay({ entry: join(import.meta.dir, "worker/obj-guards-entry.ts") });
  try {
    await seedReviewMembers(relay.mf);
    const { hub, rpc } = await reviewObject(relay.mf);
    expect(await rpc("obj_space_create", { slug: "work", key: "W", access: "org_write", settings: { review: reviewPolicy } })).toHaveProperty("result");
    const item = (await rpc("obj_create", { space: "work", kind: "issue", title: "Work" })).result!.id;
    const check = await hub.fetch("https://hub.internal/test/guards");
    const { json, guards, attempts } = (await check.json()) as {
      json: unknown[];
      guards: { name: string }[];
      attempts: { error: string; before: unknown; after: unknown }[];
    };
    expect(json).toEqual([
      { valid: 1, mode: "required", type: "object" },
      { valid: 0, mode: expect.stringMatching(/malformed JSON/i), type: expect.stringMatching(/malformed JSON/i) },
    ]);
    expect(guards.map((g) => g.name)).toEqual(["obj_review_guard_v1_done", "obj_review_guard_v1_insert", "obj_review_guard_v1_settings"]);
    expect(attempts).toHaveLength(3);
    for (const { error, before, after } of attempts) {
      expect(error).toContain("review required: this store needs an engine with review support");
      expect(after).toEqual(before);
    }
    const approve = async () => {
      const { version, material, latest_id } = (await rpc("obj_reviews", { item })).result!;
      const { review } = (await rpc("obj_review_request", { item, reviewer: "mb_n", if_version: version, if_material: material, if_review: latest_id }))
        .result!;
      expect((await rpc("obj_review_decide", { item, review: review.id, decision: "approved" }, "n")).result?.review.state).toBe("approved");
    };
    const close = () => rpc("obj_update", { item, set: { state: "done" } });
    await approve();
    const db = await relay.mf.getD1Database("DB");
    await db.prepare("UPDATE memberships SET created_at = 3 WHERE org_id = 'org' AND user_id = 'n'").run();
    expect((await close()).error?.data.code).toBe("scope_refused");
    expect((await rpc("obj_reviews", { item })).result).toMatchObject({ reviews: [{ state: "dismissed", dismissal: "ineligible" }] });
    await approve();
    expect((await close()).result?.state).toBe("done");
  } finally {
    await relay.dispose();
  }
}, 30_000);
