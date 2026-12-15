import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { enabled, ProcessTarget, type Target, targetNames, waitFor } from "./targets";
import { Wire } from "./wire";

/** the hubs that serve objectives */
const objectiveHubs = new Set(["ts", "hosted", "rust-sqlite", "rust-pg", "docker"]);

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

type Member = {
  token: string;
  wire: Wire;
  call: <T = Record<string, unknown>>(from: string, method: string, params: object) => Promise<T>;
  code: (from: string, method: string, params: object) => Promise<string | undefined>;
};

/** an account whose owner binds machine `own`; `bind` binds a member's machine with its human and the given agents */
async function fixture(
  target: Target,
  run: (f: {
    account: string;
    owner: Member;
    bind: (member: string, machine: string, agents: string[], objectives?: boolean) => Promise<Member>;
    connect: (token: string) => Promise<Wire>;
  }) => Promise<void>,
) {
  const account = `obja-${crypto.randomUUID().slice(0, 8)}`;
  const sockets: Wire[] = [];
  const connect = async (token: string) => {
    const wire = await Wire.connect(target.url, token);
    sockets.push(wire);
    return wire;
  };
  const bind = async (member: string, machine: string, agents: string[], objectives = true): Promise<Member> => {
    const { token } = await target.mint(account, member, { device: true });
    const wire = await connect(token);
    await wire.hello({ machine, bridge: true, topics: true, ...(objectives ? { objectives: true } : {}) });
    await wire.result("mirror", { endpoints: [human, ...agents.map(agent)], full: true });
    await wire.result("subscribe", { after: 0 });
    const call = <T>(from: string, method: string, params: object) => wire.result<T>("obj_forward", { from, method, params });
    const code = async (from: string, method: string, params: object) =>
      ((await wire.call("obj_forward", { from, method, params })) as { error?: { data?: { code?: string } } }).error?.data?.code;
    return { token, wire, call: call as Member["call"], code };
  };
  try {
    const owner = await bind("owner", "own", []);
    await run({ account, owner, bind, connect });
  } finally {
    await Promise.allSettled(sockets.map((socket) => socket.close()));
  }
}

describe.each(targetNames)("%s hub objectives access", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  if (!objectiveHubs.has(name)) {
    test.todo("objectives on this hub");
    return;
  }
  const target = new ProcessTarget(name);
  beforeAll(() => target.start(), 20000);
  afterAll(() => target.stop());

  test("an observer session reads objectives as its member and writes nothing", async () => {
    await fixture(target, async ({ account, owner, connect }) => {
      await owner.call("", "obj_space_create", { slug: "seen", key: "SEEN" });
      const observer = await connect(owner.token);
      await observer.hello({ observe: true });
      const spaces = await observer.result<{ spaces: { address: string }[] }>("obj_spaces", {});
      expect(spaces.spaces.map((s) => s.address)).toEqual([`${account}/seen`]);
      const refused = (await observer.call("obj_space_create", { slug: "nope", key: "NOPE" })) as { error?: { data?: { code?: string } } };
      expect(refused.error?.data?.code).toBe("unauthorized");
    });
  });

  test("a forwarded ask on an item another member assigned holds up no other call on its bridge, and answers with the reply once it comes", async () => {
    await fixture(target, async ({ account, owner, bind }) => {
      const a = await bind("asker", "a", []);
      const b = await bind("worker", "b", ["impl"]);
      await a.call("", "obj_space_create", { slug: "wait", key: "WAIT", access: "org_write" });
      const item = await owner.call<{ id: string }>("", "obj_create", { space: `${account}/wait`, kind: "issue", title: "decide", agent: `${account}/b/impl` });
      await waitFor(
        () => (b.wire.notifications("deliver") as { endpoint: string; message: { thread: string } }[]).find((d) => d.message.thread === `obj:${item.id}`),
        "the assignment's delivery",
      );
      const asking = a.call<{ answer: unknown; pending: boolean }>("", "obj_ask", { item: item.id, text: "A or B?", wait_s: 8 });
      type Delivery = { endpoint: string; message: { id: string; from: { address: string }; body: { text: string } } };
      const asked = await waitFor(
        () => (b.wire.notifications("deliver") as Delivery[]).find((d) => d.endpoint === "b/impl" && d.message.body.text.includes("A or B?")),
        "the ask's delivery",
      );
      const started = Date.now();
      await a.call("", "obj_spaces", {});
      expect(Date.now() - started).toBeLessThan(3000);
      await b.wire.result("forward", { from: "impl", params: { to: asked.message.from.address, kind: "reply", reply_to: asked.message.id, body: "B" } });
      const answered = await asking;
      expect(answered.pending).toBe(false);
      expect(answered.answer).not.toBeNull();
    });
  }, 20000);

  test("a machine's human named by address is the member who bound the machine, and my_agents holds only the agents on a member's machines", async () => {
    await fixture(target, async ({ account, owner, bind }) => {
      const bee = await bind("bee", "b", ["alice"]);
      const cee = await bind("cee", "c", ["bob"]);
      await owner.call("", "obj_space_create", { slug: "team", key: "TEAM", access: "org_write" });
      const beePrincipal = (await bee.call<{ owner: string }>("", "obj_create", { space: `${account}/team`, kind: "issue", title: "bee's own" })).owner;
      const named = await owner.call<{ owner: string }>("", "obj_create", {
        space: `${account}/team`,
        kind: "issue",
        title: "for bee",
        owner: `${account}/b/me`,
      });
      expect(named.owner).toBe(beePrincipal);
      await owner.call("", "obj_create", { space: `${account}/team`, kind: "issue", title: "alice works", agent: `${account}/b/alice` });
      await owner.call("", "obj_create", { space: `${account}/team`, kind: "issue", title: "bob works", agent: `${account}/c/bob` });
      const titles = async (m: Member, from: string) =>
        (await m.call<{ items: { title: string }[] }>(from, "obj_items", { space: `${account}/team`, view: "my_agents" })).items.map((i) => i.title);
      expect(await titles(bee, "")).toEqual(["alice works"]);
      expect(await titles(cee, "")).toEqual(["bob works"]);
      expect(await titles(cee, "bob")).toEqual(["bob works"]);
    });
  });

  test("my_agents of an agent holds the items of an agent linked under it from another machine", async () => {
    await fixture(target, async ({ account, owner, bind }) => {
      const desk = await bind("dee", "d", ["lead"]);
      const laptop = await bind("dee", "e", []);
      await laptop.wire.result("mirror", { endpoints: [{ ...agent("worker"), parent_addr: "d/lead" }] });
      await owner.call("", "obj_space_create", { slug: "linked", key: "LINK", access: "org_write" });
      await owner.call("", "obj_create", { space: `${account}/linked`, kind: "issue", title: "worker works", agent: `${account}/e/worker` });
      await owner.call("", "obj_create", { space: `${account}/linked`, kind: "issue", title: "nobody's" });
      const mine = await desk.call<{ items: { title: string }[] }>("lead", "obj_items", { space: `${account}/linked`, view: "my_agents" });
      expect(mine.items.map((i) => i.title)).toEqual(["worker works"]);
    });
  });

  test("a member who never made an objectives call is named by member:<name> and mb_<id> on another member's call", async () => {
    await fixture(target, async ({ account, owner }) => {
      await target.mint(account, "cee", { device: true });
      await target.mint(account, "dee", { device: true });
      const nameOf = (member: string) => (target.name === "hosted" ? `${member}@${account}.conformance` : member);
      const space = `${account}/dir`;
      await owner.call("", "obj_space_create", { slug: "dir", key: "DIR" });
      await owner.call("", "obj_space_member", { space, principal: `member:${nameOf("cee")}`, role: "member" });
      const deeId = target.name === "ts" ? "mb_dee" : target.name === "hosted" ? `mb_user_${account}_dee` : null;
      await owner.call("", "obj_space_member", { space, principal: deeId ?? `member:${nameOf("dee")}`, role: "member" });
      const { principals } = await owner.call<{ principals: Record<string, { id: string; kind: string; name: string }> }>("", "obj_spaces", { space });
      const cee = Object.values(principals).find((p) => p.name === nameOf("cee"));
      expect(cee?.kind).toBe("member");
      expect(cee?.id).toStartWith("mb_");
      expect(Object.values(principals).find((p) => p.name === nameOf("dee"))).toMatchObject({ kind: "member", ...(deeId ? { id: deeId } : {}) });
      const item = await owner.call<{ id: string; owner: string }>("", "obj_create", {
        space,
        kind: "issue",
        title: "for cee",
        owner: `member:${nameOf("cee")}`,
      });
      expect(item.owner).toBe(cee!.id);
      expect(await owner.code("", "obj_update", { item: item.id, set: { owner: "member:nobody" } })).toBe("not_found");
      expect(await owner.code("", "obj_space_member", { space, principal: "mb_nobody", role: "member" })).toBe("not_found");
    });
  });

  type Delivery = { seq: number; endpoint: string; message: { body: { text: string }; via?: string | null; obj?: { type: string } | null } };

  test("an ask reaches its agent's bridge with its objectives envelope on the first delivery", async () => {
    await fixture(target, async ({ account, owner, bind }) => {
      const b = await bind("worker", "b", ["impl"]);
      await owner.call("", "obj_space_create", { slug: "env", key: "ENV", access: "org_write" });
      const item = await owner.call<{ id: string }>("", "obj_create", { space: `${account}/env`, kind: "issue", title: "decide", agent: `${account}/b/impl` });
      const asked = await owner.call<{ message: string | null }>("", "obj_ask", { item: item.id, text: "A or B?" });
      expect(asked.message).toEqual(expect.any(String));
      const first = await waitFor(
        () => (b.wire.notifications("deliver") as Delivery[]).find((d) => d.message.body.text.includes("A or B?")),
        "the ask's delivery",
      );
      expect(first.message.obj?.type).toBe("asked");
      expect(first.message.via).toBe(`${account}/#obj.env.1`);
    });
  });

  test("a bridge holds replayed and live objectives mail until its agent regains space access", async () => {
    await fixture(target, async ({ account, owner, connect }) => {
      const bridge = await connect(owner.token);
      await bridge.hello({ machine: "desk", bridge: true, topics: true, objectives: true });
      await bridge.result("mirror", { endpoints: [agent("lead")], full: true });
      const subscribe = () => bridge.result("subscribe", { after: 0 });
      const deliveries = () => bridge.notifications("deliver") as Delivery[];
      const space = `${account}/work`;
      const principal = `${account}/desk/lead`;
      await owner.call("", "obj_space_create", { slug: "work", key: "WORK", access: "private" });
      await owner.call("", "obj_space_member", { space, principal, role: "member" });
      const item = await owner.call<{ id: string }>("", "obj_create", { space, kind: "issue", title: "Private", agent: principal });
      await owner.wire.result("forward", { from: "", params: { to: "desk/lead", body: "plain" } });
      await owner.call("", "obj_space_member", { space, principal, remove: true });
      expect(await subscribe()).toMatchObject({ replayed: 1 });
      expect(deliveries()).toMatchObject([{ message: { body: { text: "plain" } } }]);
      const ask = await owner.call<{ message: string | null }>("", "obj_ask", { item: item.id, text: "Private question" });
      expect(ask.message).toBeString();
      await bridge.result("ack", { seqs: [deliveries()[0]!.seq] });
      expect(deliveries()).toHaveLength(1);
      await owner.call("", "obj_space_member", { space, principal, role: "member" });
      expect(await subscribe()).toMatchObject({ replayed: 2 });
      expect(deliveries().slice(1)).toMatchObject([
        { message: { obj: { type: "assigned", item: item.id } } },
        { message: { id: ask.message, obj: { type: "asked", item: item.id } } },
      ]);
    });
  });

  test("a bridge without objectives never gets an objectives message, live or replayed", async () => {
    await fixture(target, async ({ account, owner, bind }) => {
      const c = await bind("plain", "c", ["old"], false);
      await owner.call("", "obj_space_create", { slug: "env", key: "ENV", access: "org_write" });
      await owner.call("", "obj_create", { space: `${account}/env`, kind: "issue", title: "for the old one", agent: `${account}/c/old` });
      await c.wire.result("subscribe", { after: 0 });
      await Bun.sleep(200);
      expect((c.wire.notifications("deliver") as Delivery[]).filter((d) => d.message.obj != null)).toEqual([]);
    });
  });

  test("hello reports the objectives limits a hub serves", async () => {
    await fixture(target, async ({ owner }) => {
      const observer = await Wire.connect(target.url, owner.token);
      try {
        const { limits } = (await observer.hello({ observe: true })) as { limits: Record<string, unknown> };
        expect(limits).toMatchObject({
          objSpacesMax: 256,
          objItemsMax: 1_000_000,
          objDepthMax: 16,
          objBatchOps: 100,
          objFilterNodes: 64,
          objPageMax: 200,
          objInboxMax: 10_000,
          objMembersMax: 1000,
          objLabelsMax: 1000,
          objRelationsMax: 256,
          objLinksMax: 256,
          objViewsMax: 500,
        });
      } finally {
        await observer.close();
      }
    });
  });

  test("an item's topic takes subscribe, unsubscribe and mute through the topic methods, and refuses publish and creation", async () => {
    await fixture(target, async ({ account, owner, bind }) => {
      const b = await bind("worker", "b", ["impl"]);
      await owner.call("", "obj_space_create", { slug: "top", key: "TOP", access: "org_write" });
      await owner.call("", "obj_create", { space: `${account}/top`, kind: "issue", title: "watched" });
      const topic = `${account}/#obj.top.1`;
      const forward = (method: string, params: object) => b.wire.call("topic_forward", { from: "impl", method, params });
      const subscribed = (await forward("subscribe", { topic, replay: true })) as { result?: { subscribed: boolean; events?: { type: string }[] } };
      expect(subscribed.result?.subscribed).toBe(true);
      expect(subscribed.result?.events?.map((e) => e.type)).toContain("created");
      const muted = (await forward("mute", { topic, muted: true })) as { result?: { subscribed: boolean } };
      expect(muted.result?.subscribed).toBe(false);
      const code = (frame: unknown) => (frame as { error?: { data?: { code?: string } } }).error?.data?.code;
      expect(code(await forward("publish", { topic, body: "hi" }))).toBe("invalid_params");
      expect(code(await forward("topic_create", { topic: `${account}/#obj.made` }))).toBe("invalid_params");
    });
  });

  test("an objectives topic of another home is not found", async () => {
    await fixture(target, async ({ account, owner }) => {
      await owner.call("", "obj_space_create", { slug: "work", key: "WORK" });
      await owner.call("", "obj_create", { space: `${account}/work`, kind: "issue", title: "here" });
      expect((await owner.call<{ subscribed: boolean }>("", "obj_subscribe", { topic: `${account}/#obj.work.1` })).subscribed).toBe(true);
      expect(await owner.code("", "obj_subscribe", { topic: "other-org/#obj.work.1", replay: true })).toBe("not_found");
    });
  });

  test("removing a machine releases its agents' open items, keeping each as the item's last agent", async () => {
    await fixture(target, async ({ account, owner, bind, connect }) => {
      await bind("worker", "b", ["impl"]);
      await owner.call("", "obj_space_create", { slug: "rel", key: "REL", access: "org_write" });
      const item = await owner.call<{ id: string; agent: string }>("", "obj_create", {
        space: `${account}/rel`,
        kind: "issue",
        title: "in flight",
        agent: `${account}/b/impl`,
      });
      const observer = await connect(owner.token);
      await observer.hello({ observe: true });
      await observer.result("machines_rm", { name: "b" });
      const after = await owner.call<{ agent: string | null; last_agent: string | null }>("", "obj_get", { item: item.id });
      expect(after.agent).toBeNull();
      expect(after.last_agent).toBe(item.agent);
    });
  });
});
