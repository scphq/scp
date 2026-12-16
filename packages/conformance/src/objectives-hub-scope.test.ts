import { afterAll, beforeAll, describe, expect, onTestFinished, test } from "bun:test";
import { enabled, ProcessTarget, type Target, targetNames, waitFor } from "./targets";
import { Wire } from "./wire";

/** the hubs that serve objectives so far; the others list the scenarios as todo */
const objectiveHubs = new Set(["ts", "hosted", "rust-sqlite", "rust-pg", "docker"]);

const HIDDEN = "an item you can't see";

type Item = { id: string; short_id: string; address: string; title: string };
type Event = { type: string; item: string | null; summary: string; changes: Record<string, unknown> | null };
type Delivery = { endpoint: string; message: { obj?: { item: string; type: string }; body: { text: string } } };

const agent = (handle: string) => ({
  address: `me/${handle}`,
  kind: "agent",
  harness: "cli",
  model: null,
  cwd: null,
  labels: {},
  status: null,
  presence: "online",
  last_seen: "2026-01-01T00:00:00.000Z",
  title: null,
  wake: null,
  tree: handle,
  parent_ep: null,
  parent_addr: null,
  depth: 0,
  rules: null,
  caps: null,
  incarnation: `${handle}.1`,
});
const human = {
  address: "me/",
  kind: "human",
  harness: null,
  model: null,
  cwd: null,
  labels: {},
  status: null,
  presence: "online",
  last_seen: null,
  title: null,
  wake: null,
};

/** whatever of `item` `value` names: its id, short id, address or title */
const discloses = (value: unknown, item: Item) => {
  const text = JSON.stringify(value);
  return [item.id, item.short_id, item.address, item.title].filter((s) => text.includes(s));
};

type Member = { wire: Wire; call: <T = Record<string, unknown>>(from: string, method: string, params: object) => Promise<T> };

/**
 * an account whose owner binds machine `own` and creates both spaces, so reads both, and two plain members: `bee` binds machine `b` with agent alice,
 * `cee` binds machine `c` with agent bob. Space `alpha` admits only bee and alice, space `beta` only cee and bob. Each member's principal
 * id is the hub's own: read from the owner of an item it creates in an org-writable space
 */
async function fixture(target: Target, run: (f: { account: string; owner: Member; bee: Member; cee: Member }) => Promise<void>) {
  const account = `objs-${crypto.randomUUID().slice(0, 8)}`;
  const sockets: Wire[] = [];
  let pending: string | undefined;
  onTestFinished(() => {
    if (pending) console.error(`No result for ${pending}`);
  });
  const bind = async (member: string, machine: string, endpoints: object[]): Promise<Member> => {
    const { token } = await target.mint(account, member, { device: true });
    const wire = await Wire.connect(target.url, token);
    sockets.push(wire);
    await wire.hello({ machine, bridge: true, topics: true, objectives: true });
    await wire.result("mirror", { endpoints, full: true });
    await wire.result("subscribe", { after: 0 });
    const call = async <T>(from: string, method: string, params: object) => {
      pending = `obj_forward(${method}) from ${member}${from ? `/${from}` : ""}`;
      try {
        return await wire.result<T>("obj_forward", { from, method, params });
      } finally {
        pending = undefined;
      }
    };
    return { wire, call: call as Member["call"] };
  };
  try {
    const owner = await bind("owner", "own", [human]);
    const bee = await bind("bee", "b", [human, agent("alice")]);
    const cee = await bind("cee", "c", [human, agent("bob")]);
    await owner.call("", "obj_space_create", { slug: "lobby", key: "LOB", access: "org_write" });
    const principal = async (m: Member) =>
      (await m.call<{ owner: string }>("", "obj_create", { space: `${account}/lobby`, kind: "issue", title: "hello" })).owner;
    await owner.call("", "obj_space_create", { slug: "alpha", key: "ALP", access: "private" });
    await owner.call("", "obj_space_create", { slug: "beta", key: "BET", access: "private" });
    await owner.call("", "obj_space_member", { space: `${account}/alpha`, principal: await principal(bee), role: "member" });
    await owner.call("", "obj_space_member", { space: `${account}/alpha`, principal: `${account}/b/alice`, role: "member" });
    await owner.call("", "obj_space_member", { space: `${account}/beta`, principal: await principal(cee), role: "member" });
    await owner.call("", "obj_space_member", { space: `${account}/beta`, principal: `${account}/c/bob`, role: "member" });
    await run({ account, owner, bee, cee });
  } finally {
    await Promise.allSettled(sockets.map((socket) => socket.close()));
  }
}

const events = async (m: Member, space: string, item: string) => (await m.call<{ events: Event[] }>("", "obj_events", { space, item })).events;

describe.each(targetNames)("%s hub objectives read scope", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  if (!objectiveHubs.has(name)) {
    test.todo("objectives read scope on this hub");
    return;
  }
  const target = new ProcessTarget(name);
  beforeAll(() => target.start(), 20000);
  afterAll(() => target.stop());

  const options = name === "hosted" ? { timeout: 30000 } : {};
  test("a relation across spaces shows each member the other end hidden, in events, replays, notifications and messages", options, async () => {
    await fixture(target, async ({ account, owner, bee, cee }) => {
      const a = await owner.call<Item>("", "obj_create", {
        space: `${account}/alpha`,
        kind: "issue",
        title: "alpha visible work",
        agent: `${account}/b/alice`,
      });
      const b = await owner.call<Item>("", "obj_create", { space: `${account}/beta`, kind: "issue", title: "beta hidden work" });
      expect(
        ((await bee.wire.call("obj_forward", { from: "", method: "obj_get", params: { item: b.id } })) as { error?: { data?: { code?: string } } }).error?.data
          ?.code,
      ).toBe("not_found");
      await bee.call("", "obj_subscribe", { item: a.id });
      await cee.call("", "obj_subscribe", { item: b.id });
      const rel = await owner.call<{ id: string }>("", "obj_put", { type: "relation", item: a.id, relation: "blocks", to: b.id });

      expect((await events(bee, `${account}/alpha`, a.id)).find((e) => e.type === "related")).toMatchObject({
        summary: `blocks ${HIDDEN}`,
        changes: { relation: { to: { type: "blocks", to: { hidden: true } } } },
      });
      expect((await events(cee, `${account}/beta`, b.id)).find((e) => e.type === "related")).toMatchObject({
        summary: `blocked by ${HIDDEN}`,
        changes: { relation: { to: { type: "blocks", from: { hidden: true } } } },
      });
      expect(discloses(await bee.call("", "obj_events", { space: `${account}/alpha` }), b)).toEqual([]);
      expect(discloses(await cee.call("", "obj_events", { space: `${account}/beta` }), a)).toEqual([]);
      expect(discloses(await bee.call("alice", "obj_events", { space: `${account}/alpha` }), b)).toEqual([]);
      expect((await events(owner, `${account}/alpha`, a.id)).find((e) => e.type === "related")).toMatchObject({
        summary: "blocks BET-1",
        changes: { relation: { to: { type: "blocks", to: b.id } } },
      });
      expect((await events(owner, `${account}/beta`, b.id)).find((e) => e.type === "related")).toMatchObject({
        summary: "blocked by ALP-1",
        changes: { relation: { to: { type: "blocks", from: a.id } } },
      });

      const replay = await bee.call<{ events?: Event[] }>("", "obj_subscribe", { topic: `${account}/#obj.alpha.1`, replay: true });
      expect(replay.events?.some((e) => e.summary === `blocks ${HIDDEN}`)).toBe(true);
      expect(discloses(replay, b)).toEqual([]);

      type Notes = { notifications: { type?: string; summary: string }[] };
      const beeNotes = await bee.call<Notes>("", "obj_inbox", {});
      expect(beeNotes.notifications.map((n) => n.summary)).toContain(`blocks ${HIDDEN}`);
      expect(discloses(beeNotes, b)).toEqual([]);
      const ceeNotes = await cee.call<Notes>("", "obj_inbox", {});
      expect(ceeNotes.notifications.map((n) => n.summary)).toContain(`blocked by ${HIDDEN}`);
      expect(discloses(ceeNotes, a)).toEqual([]);

      const loud = () => (bee.wire.notifications("deliver") as Delivery[]).filter((d) => d.endpoint === "b/alice" && d.message.obj?.type === "related");
      await waitFor(() => loud().length === 1, "alice's loud related message");
      expect(loud()[0]!.message.body.text).toBe(`ALP-1 blocks ${HIDDEN}`);
      expect(discloses(bee.wire.notifications("deliver"), b)).toEqual([]);

      await owner.call("", "obj_rm", { type: "relation", id: rel.id });
      expect((await events(bee, `${account}/alpha`, a.id)).find((e) => e.type === "unrelated")).toMatchObject({
        summary: `no longer blocks ${HIDDEN}`,
        changes: { relation: { from: { type: "blocks", to: { hidden: true } }, to: null } },
      });
      expect((await events(owner, `${account}/alpha`, a.id)).find((e) => e.type === "unrelated")).toMatchObject({ summary: "no longer blocks BET-1" });
    });
  });

  test("views leave out the other end a member cannot read, and include it for the steward", options, async () => {
    await fixture(target, async ({ account, owner, bee, cee }) => {
      const a = await owner.call<Item>("", "obj_create", { space: `${account}/alpha`, kind: "issue", title: "alpha visible work" });
      const b = await owner.call<Item>("", "obj_create", { space: `${account}/beta`, kind: "issue", title: "beta hidden work" });
      const dup = await owner.call<Item>("", "obj_create", { space: `${account}/alpha`, kind: "issue", title: "alpha duplicate" });
      await owner.call("", "obj_put", { type: "relation", item: a.id, relation: "related", to: b.id });
      await owner.call("", "obj_put", { type: "relation", item: dup.id, relation: "duplicate", to: b.id });
      await owner.call("", "obj_put", { type: "relation", item: dup.id, relation: "related", to: a.id });

      type Relation = { from_short_id: string; to_short_id: string };
      const relations = async (m: Member, item: string) =>
        (await m.call<{ relations: { records: Relation[] } }>("", "obj_get", { item, include: ["relations", "events"] })).relations.records;
      expect((await relations(bee, a.id)).map((r) => [r.from_short_id, r.to_short_id].sort())).toEqual([["ALP-1", "ALP-2"]]);
      expect(discloses(await bee.call("", "obj_get", { item: a.id, include: ["relations", "events"] }), b)).toEqual([]);
      expect(discloses(await bee.call("", "obj_get", { item: dup.id, include: ["relations", "events"] }), b)).toEqual([]);
      expect(discloses(await cee.call("", "obj_get", { item: b.id, include: ["relations", "events"] }), a)).toEqual([]);
      expect(discloses(await cee.call("", "obj_get", { item: b.id, include: ["relations", "events"] }), dup)).toEqual([]);
      expect((await relations(owner, a.id)).length).toBe(2);
      expect((await relations(owner, dup.id)).map((r) => r.to_short_id)).toContain("BET-1");

      expect((await events(bee, `${account}/alpha`, dup.id)).find((e) => e.summary.startsWith("duplicates"))).toMatchObject({
        summary: `duplicates ${HIDDEN}`,
        changes: { relation: { to: { type: "duplicate", to: { hidden: true } } } },
      });
      expect((await events(cee, `${account}/beta`, b.id)).filter((e) => e.type === "related").map((e) => e.summary)).toEqual([
        `related to ${HIDDEN}`,
        `duplicated by ${HIDDEN}`,
      ]);

      type Context = { related: (Item & { relation: string })[]; related_hidden: number; activity: Event[] };
      const beeCtx = await bee.call<Context>("", "obj_context", { item: a.id });
      expect(beeCtx.related.map((r) => [r.short_id, r.relation])).toEqual([["ALP-2", "related"]]);
      expect(beeCtx.related_hidden).toBe(1);
      expect(beeCtx.activity.some((e) => e.summary === `relates to ${HIDDEN}`)).toBe(true);
      expect(discloses(beeCtx, b)).toEqual([]);
      const ceeCtx = await cee.call<Context>("", "obj_context", { item: b.id });
      expect(ceeCtx.related).toEqual([]);
      expect(ceeCtx.related_hidden).toBe(2);
      expect(discloses(ceeCtx, a)).toEqual([]);
      expect(discloses(ceeCtx, dup)).toEqual([]);
      const ownerCtx = await owner.call<Context>("", "obj_context", { item: b.id });
      expect(ownerCtx.related.map((r) => r.short_id).sort()).toEqual(["ALP-1", "ALP-2"]);
      expect(ownerCtx.activity.some((e) => e.summary === "related to ALP-1")).toBe(true);
    });
  });

  test("a project's initiatives outside a member's scope are left out of its view and hidden in its events", async () => {
    await fixture(target, async ({ account, owner, bee }) => {
      const goal = await owner.call<Item>("", "obj_create", { space: `${account}/beta`, kind: "initiative", title: "beta hidden goal" });
      const project = await owner.call<Item>("", "obj_create", { space: `${account}/alpha`, kind: "project", title: "alpha project" });
      await owner.call("", "obj_update", { item: project.id, set: { initiatives: [goal.short_id] } });
      expect((await bee.call<{ initiatives: string[] }>("", "obj_get", { item: project.id })).initiatives).toEqual([]);
      expect((await owner.call<{ initiatives: string[] }>("", "obj_get", { item: project.id })).initiatives).toEqual([goal.id]);
      const linked = (await events(bee, `${account}/alpha`, project.id)).find((e) => e.changes && "initiatives" in e.changes);
      expect(linked?.changes).toMatchObject({ initiatives: { from: [], to: [{ hidden: true }] } });
      expect(discloses(await bee.call("", "obj_events", { space: `${account}/alpha` }), goal)).toEqual([]);
      expect(discloses(await bee.call("", "obj_items", { space: `${account}/alpha` }), goal)).toEqual([]);
      const steward = (await events(owner, `${account}/alpha`, project.id)).find((e) => e.changes && "initiatives" in e.changes);
      expect(steward?.changes).toMatchObject({ initiatives: { to: [goal.id] } });
    });
  });
});
