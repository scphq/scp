import { expect } from "bun:test";
import { waitFor } from "../targets";
import { type BrokerFixture, brokerSuite, test } from "./suite";
import type { BrokerWire } from "./wire";

type Item = { id: string; short_id: string; address: string; title: string };
type Event = { type: string; item: string | null; summary: string; changes: Record<string, unknown> | null };
type Frame = { method?: string; params?: { space?: string; event?: Event } };
type Message = { obj?: { item: string; type: string }; body: { text: string } };

const HIDDEN = "an item you can't see";

const create = (wire: BrokerWire, params: Record<string, unknown>) => wire.request<Item>("obj_create", params);
const events = async (wire: BrokerWire, space: string, item: string) => (await wire.request<{ events: Event[] }>("obj_events", { space, item })).events;
const objFrames = (wire: BrokerWire) => (wire.frames as Frame[]).filter((f) => f.method === "obj");
const inbox = async (wire: BrokerWire) => (await wire.request<{ messages: Message[] }>("inbox")).messages;

/** asserts that nothing in `value` names `item`: neither its id, short id, address nor title */
const discloses = (value: unknown, item: Item) => {
  const text = JSON.stringify(value);
  return [item.id, item.short_id, item.address, item.title].filter((s) => text.includes(s));
};

/**
 * the human (a steward) with two private spaces: `alpha` where only agent alice is a member, `beta` where only agent bob is;
 * every party watches before anything is related
 */
async function setup(broker: BrokerFixture) {
  const human = await broker.human();
  const alice = await broker.agent("alice", "codex");
  const bob = await broker.agent("bob", "codex");
  await human.request("obj_space_create", { slug: "alpha", key: "ALP", name: "Alpha", access: "private" });
  await human.request("obj_space_create", { slug: "beta", key: "BET", name: "Beta", access: "private" });
  await human.request("obj_space_member", { space: "local/alpha", principal: "local/alice", role: "member" });
  await human.request("obj_space_member", { space: "local/beta", principal: "local/bob", role: "member" });
  const watcher = await broker.human();
  for (const wire of [alice, bob, watcher]) await wire.request("obj_watch", {});
  const a = await create(human, { space: "alpha", kind: "issue", title: "alpha visible work", agent: "local/alice" });
  const b = await create(human, { space: "beta", kind: "issue", title: "beta hidden work", agent: "local/bob" });
  return { human, alice, bob, watcher, a, b };
}

brokerSuite("broker objectives read scope", (start) => {
  test("a relation across spaces shows each reader the other end hidden, in events, watch frames, replays and messages", async () => {
    const broker = await start();
    const { human, alice, bob, watcher, a, b } = await setup(broker);
    const rel = await human.request<{ id: string }>("obj_put", { type: "relation", item: a.id, relation: "blocks", to: b.id });

    const aliceRelated = (await events(alice, "alpha", a.id)).find((e) => e.type === "related");
    expect(aliceRelated).toMatchObject({ item: a.id, summary: `blocks ${HIDDEN}`, changes: { relation: { to: { type: "blocks", to: { hidden: true } } } } });
    const bobRelated = (await events(bob, "beta", b.id)).find((e) => e.type === "related");
    expect(bobRelated).toMatchObject({
      item: b.id,
      summary: `blocked by ${HIDDEN}`,
      changes: { relation: { to: { type: "blocks", from: { hidden: true } } } },
    });
    expect(discloses(await alice.request("obj_events", { space: "alpha" }), b)).toEqual([]);
    expect(discloses(await bob.request("obj_events", { space: "beta" }), a)).toEqual([]);

    expect((await events(human, "alpha", a.id)).find((e) => e.type === "related")).toMatchObject({
      summary: "blocks BET-1",
      changes: { relation: { to: { type: "blocks", to: b.id } } },
    });
    expect((await events(human, "beta", b.id)).find((e) => e.type === "related")).toMatchObject({
      summary: "blocked by ALP-1",
      changes: { relation: { to: { type: "blocks", from: a.id } } },
    });

    const related = (wire: BrokerWire, space: string) => objFrames(wire).filter((f) => f.params?.space === space && f.params?.event?.type === "related");
    await waitFor(() => related(alice, "local/alpha").length === 1, "alice's related frame");
    await waitFor(() => related(bob, "local/beta").length === 1, "bob's related frame");
    await waitFor(() => related(watcher, "local/alpha").length === 1 && related(watcher, "local/beta").length === 1, "the steward's related frames");
    expect(related(alice, "local/alpha")[0]!.params!.event).toMatchObject({
      summary: `blocks ${HIDDEN}`,
      changes: { relation: { to: { to: { hidden: true } } } },
    });
    expect(related(bob, "local/beta")[0]!.params!.event).toMatchObject({
      summary: `blocked by ${HIDDEN}`,
      changes: { relation: { to: { from: { hidden: true } } } },
    });
    expect(discloses(objFrames(alice), b)).toEqual([]);
    expect(discloses(objFrames(bob), a)).toEqual([]);
    expect(related(watcher, "local/alpha")[0]!.params!.event).toMatchObject({ summary: "blocks BET-1", changes: { relation: { to: { to: b.id } } } });
    expect(related(watcher, "local/beta")[0]!.params!.event).toMatchObject({ summary: "blocked by ALP-1", changes: { relation: { to: { from: a.id } } } });

    const replay = await alice.request<{ replayed: number; events?: Event[] }>("subscribe", { topic: "local/#obj.alpha.1", replay: true });
    expect(replay.events?.some((e) => e.type === "related" && e.summary === `blocks ${HIDDEN}`)).toBe(true);
    expect(discloses(replay, b)).toEqual([]);

    await waitFor(async () => (await inbox(alice)).some((m) => m.obj?.type === "related"), "alice's loud related message");
    expect((await inbox(alice)).find((m) => m.obj?.type === "related")!.body.text).toBe(`ALP-1 blocks ${HIDDEN}`);
    expect(discloses(await inbox(alice), b)).toEqual([]);

    await human.request("obj_rm", { type: "relation", id: rel.id });
    expect((await events(alice, "alpha", a.id)).find((e) => e.type === "unrelated")).toMatchObject({
      summary: `no longer blocks ${HIDDEN}`,
      changes: { relation: { from: { type: "blocks", to: { hidden: true } }, to: null } },
    });
    expect((await events(human, "alpha", a.id)).find((e) => e.type === "unrelated")).toMatchObject({ summary: "no longer blocks BET-1" });
    await waitFor(() => objFrames(alice).some((f) => f.params?.event?.type === "unrelated"), "alice's unrelated frame");
    expect(discloses(objFrames(alice), b)).toEqual([]);
  });

  test("views leave out the other end a reader cannot read, and include it for the steward", async () => {
    const broker = await start();
    const { human, alice, bob, watcher, a, b } = await setup(broker);
    const dup = await create(human, { space: "alpha", kind: "issue", title: "alpha duplicate" });
    await human.request("obj_put", { type: "relation", item: a.id, relation: "related", to: b.id });
    await human.request("obj_put", { type: "relation", item: dup.id, relation: "duplicate", to: b.id });
    await human.request("obj_put", { type: "relation", item: dup.id, relation: "related", to: a.id });

    type Relation = { from: string; to: string; from_short_id: string; to_short_id: string };
    const relations = async (wire: BrokerWire, item: string) =>
      (await wire.request<{ relations: { records: Relation[] } }>("obj_get", { item, include: ["relations", "events"] })).relations.records;
    expect((await relations(alice, a.id)).map((r) => [r.from_short_id, r.to_short_id].sort())).toEqual([["ALP-1", "ALP-2"]]);
    expect(discloses(await alice.request("obj_get", { item: a.id, include: ["relations", "events"] }), b)).toEqual([]);
    expect(discloses(await alice.request("obj_get", { item: dup.id, include: ["relations", "events"] }), b)).toEqual([]);
    expect((await relations(human, a.id)).length).toBe(2);
    expect((await relations(human, dup.id)).map((r) => r.to_short_id)).toContain("BET-1");
    expect(discloses(await bob.request("obj_get", { item: b.id, include: ["relations", "events"] }), a)).toEqual([]);
    expect(discloses(await bob.request("obj_get", { item: b.id, include: ["relations", "events"] }), dup)).toEqual([]);

    const dupEvents = await events(alice, "alpha", dup.id);
    expect(dupEvents.find((e) => e.type === "related" && e.summary.startsWith("duplicates"))).toMatchObject({
      summary: `duplicates ${HIDDEN}`,
      changes: { relation: { to: { type: "duplicate", to: { hidden: true } } } },
    });
    const bobDup = (await events(bob, "beta", b.id)).filter((e) => e.type === "related").map((e) => e.summary);
    expect(bobDup).toEqual([`related to ${HIDDEN}`, `duplicated by ${HIDDEN}`]);

    type Context = { related: (Item & { relation: string })[]; related_hidden: number; activity: Event[] };
    const aliceCtx = await alice.request<Context>("obj_context", { item: a.id });
    expect(aliceCtx.related.map((r) => [r.short_id, r.relation])).toEqual([["ALP-2", "related"]]);
    expect(aliceCtx.related_hidden).toBe(1);
    expect(aliceCtx.activity.some((e) => e.summary === `relates to ${HIDDEN}`)).toBe(true);
    expect(discloses(aliceCtx, b)).toEqual([]);
    const bobCtx = await bob.request<Context>("obj_context", { item: b.id });
    expect(bobCtx.related).toEqual([]);
    expect(bobCtx.related_hidden).toBe(2);
    expect(discloses(bobCtx, a)).toEqual([]);
    expect(discloses(bobCtx, dup)).toEqual([]);
    const humanCtx = await human.request<Context>("obj_context", { item: b.id });
    expect(humanCtx.related.map((r) => r.short_id).sort()).toEqual(["ALP-1", "ALP-2"]);
    expect(humanCtx.related_hidden).toBe(0);
    expect(humanCtx.activity.some((e) => e.summary === "related to ALP-1")).toBe(true);

    await waitFor(() => objFrames(bob).filter((f) => f.params?.event?.type === "related").length === 2, "bob's related frames");
    expect(discloses(objFrames(bob), a)).toEqual([]);
    expect(discloses(objFrames(bob), dup)).toEqual([]);
    await waitFor(() => objFrames(watcher).filter((f) => f.params?.event?.type === "related").length === 6, "the steward's related frames");
    expect(JSON.stringify(objFrames(watcher))).toContain(b.id);
  });

  test("a project's initiatives outside the reader's scope are left out of its view and hidden in its events", async () => {
    const broker = await start();
    const { human, alice, watcher } = await setup(broker);
    const goal = await create(human, { space: "beta", kind: "initiative", title: "beta hidden goal" });
    const project = await create(human, { space: "alpha", kind: "project", title: "alpha project" });
    await human.request("obj_update", { item: project.id, set: { initiatives: [goal.short_id] } });

    expect((await alice.request<{ initiatives: string[] }>("obj_get", { item: project.id })).initiatives).toEqual([]);
    expect((await human.request<{ initiatives: string[] }>("obj_get", { item: project.id })).initiatives).toEqual([goal.id]);
    const linked = (await events(alice, "alpha", project.id)).find((e) => e.changes && "initiatives" in e.changes);
    expect(linked?.changes).toMatchObject({ initiatives: { from: [], to: [{ hidden: true }] } });
    expect(discloses(await alice.request("obj_events", { space: "alpha" }), goal)).toEqual([]);
    expect(discloses(await alice.request("obj_items", { space: "alpha" }), goal)).toEqual([]);
    const steward = (await events(human, "alpha", project.id)).find((e) => e.changes && "initiatives" in e.changes);
    expect(steward?.changes).toMatchObject({ initiatives: { to: [goal.id] } });

    const isLink = (f: Frame) => !!f.params?.event?.changes && "initiatives" in f.params.event.changes;
    await waitFor(() => objFrames(alice).some(isLink), "alice's initiatives frame");
    await waitFor(() => objFrames(watcher).some(isLink), "the steward's initiatives frame");
    expect(objFrames(alice).find(isLink)!.params!.event!.changes).toMatchObject({ initiatives: { to: [{ hidden: true }] } });
    expect(discloses(objFrames(alice), goal)).toEqual([]);
    expect(objFrames(watcher).find(isLink)!.params!.event!.changes).toMatchObject({ initiatives: { to: [goal.id] } });
  });
});
