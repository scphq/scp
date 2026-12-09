import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { ensureBuilt, Machine } from "./machines";
import { enabled, ProcessTarget, type Target, targetNames, waitFor } from "./targets";
import { Wire } from "./wire";

/** the hubs that serve topics so far; the others list the scenarios as todo */
const topicHubs = new Set(["ts", "hosted", "rust-sqlite", "rust-pg"]);

type Published = { id: string; topic: string; seq: number; reached: number; queued: number; refused: number; refusals?: { address: string; code: string }[] };
type Delivery = { seq: number; endpoint: string; message: { id: string; via?: string; to: string; from: { address: string }; body: { text: string } } };

const view = (handle: string, extra: object = {}) => ({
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
  ...extra,
});
const deliveries = (wire: Wire, id: string) => (wire.notifications("deliver") as Delivery[]).filter((d) => d.message.id === id);
const topic = (wire: Wire, from: string, method: string, params: object, extra: object = {}) =>
  wire.result<Record<string, unknown>>("topic_forward", { from, method, params, ...extra });

async function fixture(
  target: Target,
  run: (f: { account: string; token: string; bridge: (machine: string, endpoints: object[], topics?: boolean) => Promise<Wire> }) => Promise<void>,
) {
  const account = `topic-${crypto.randomUUID().slice(0, 8)}`;
  const { token } = await target.mint(account, "member-a", { device: true });
  const sockets: Wire[] = [];
  const bridge = async (machine: string, endpoints: object[], topics = true) => {
    const wire = await Wire.connect(target.url, token);
    sockets.push(wire);
    const hello = (await wire.hello({ machine, bridge: true, ...(topics ? { topics: true } : {}) })) as { capabilities: string[] };
    expect(hello.capabilities).toContain("topics");
    if (endpoints.length) await wire.result("mirror", { endpoints, full: true });
    await wire.result("subscribe", { after: 0 });
    return wire;
  };
  try {
    await run({ account, token, bridge });
  } finally {
    await Promise.allSettled(sockets.map((socket) => socket.close()));
  }
}

describe.each(targetNames)("%s hub topics", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  if (!topicHubs.has(name)) {
    test.todo("global topics on this hub");
    return;
  }
  const target = new ProcessTarget(name);
  beforeAll(() => target.start(), 20000);
  afterAll(() => target.stop());

  test("a publish fans out across machines through each bridge, with via, to the owner's descendants on any machine", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const a = await bridge("a", [view("boss"), view("w1", { tree: "boss", parent_ep: "boss", depth: 1 })]);
      const b = await bridge("b", [view("w2", { parent_addr: "a/boss" }), view("stranger")]);
      expect(await topic(a, "boss", "topic_create", { topic: `${account}/#news` })).toMatchObject({
        topic: `${account}/#news`,
        access: "private",
        subscribed: true,
      });
      await topic(a, "w1", "subscribe", { topic: `${account}/#news` });
      await topic(b, "w2", "subscribe", { topic: `${account}/#news` });
      expect((await b.call("topic_forward", { from: "stranger", method: "subscribe", params: { topic: `${account}/#news` } })).error?.data?.code).toBe(
        "not_found",
      );
      const sent = (await topic(a, "boss", "publish", { topic: `${account}/#news`, body: "to all" })) as Published;
      expect(sent).toMatchObject({ topic: `${account}/#news`, seq: 1, reached: 2, queued: 0, refused: 0 });
      expect(sent).not.toHaveProperty("deliveries");
      for (const [wire, endpoint] of [
        [a, "a/w1"],
        [b, "b/w2"],
      ] as const) {
        const [delivery] = await waitFor(() => (deliveries(wire, sent.id).length ? deliveries(wire, sent.id) : undefined), "topic delivery");
        expect(delivery).toMatchObject({ endpoint, message: { via: `${account}/#news`, to: `${account}/#news`, from: { address: `${account}/a/boss` } } });
      }
      expect(deliveries(a, sent.id)).toHaveLength(1);
    });
  });

  test("a machine whose bridge did not say topics is never admitted, and an opened topic reaches the account", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const a = await bridge("a", [view("boss")]);
      const b = await bridge("b", [view("peer")]);
      const old = await bridge("old", [view("legacy")], false);
      await topic(a, "boss", "topic_create", { topic: `${account}/#all`, open: "org" });
      await topic(b, "peer", "subscribe", { topic: `${account}/#all` });
      const refused = await old.call("topic_forward", { from: "legacy", method: "subscribe", params: { topic: `${account}/#all` } });
      expect(refused.error?.data?.code).toBe("invalid_params");
      expect(
        (await a.call("topic_forward", { from: "boss", method: "topic_add", params: { topic: `${account}/#all`, endpoint: "old/legacy" } })).error?.data?.code,
      ).toBe("not_found");
      const sent = (await topic(a, "boss", "publish", { topic: `${account}/#all`, body: "hi" })) as Published;
      expect(sent).toMatchObject({ reached: 1, refused: 0 });
      await waitFor(() => deliveries(b, sent.id)[0], "peer delivery");
      expect(old.notifications("deliver")).toEqual([]);
    });
  });

  test("a refused subscriber on one machine leaves the others, and a late joiner replays through its bridge", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const a = await bridge("a", [view("boss")]);
      const b = await bridge("b", [view("ok"), view("closed", { rules: { in: ["ep:nobody"] } })]);
      await topic(a, "boss", "topic_create", { topic: `${account}/#r`, open: "org", retain: 2 });
      await topic(b, "ok", "subscribe", { topic: `${account}/#r` });
      await topic(b, "closed", "subscribe", { topic: `${account}/#r` });
      const sent = (await topic(a, "boss", "publish", { topic: `${account}/#r`, body: "one" })) as Published;
      expect(sent).toMatchObject({ reached: 1, refused: 1 });
      await waitFor(() => deliveries(b, sent.id)[0], "ok delivery");
      expect(deliveries(b, sent.id).map((d) => d.endpoint)).toEqual(["b/ok"]);
      await b.result("mirror", { endpoints: [view("late")], full: false });
      expect(await topic(b, "late", "subscribe", { topic: `${account}/#r`, replay: true })).toEqual({ topic: `${account}/#r`, cursor: 1, replayed: 1 });
      await waitFor(() => deliveries(b, sent.id).find((d) => d.endpoint === "b/late"), "replayed delivery");
    });
  });

  test("a hub client publishes and lists topics, a send to a topic is refused, and the owner removes it", async () => {
    await fixture(target, async ({ account, token, bridge }) => {
      const a = await bridge("a", [view("boss")]);
      await topic(a, "boss", "topic_create", { topic: `${account}/#c`, open: "org" });
      const client = await Wire.connect(target.url, token);
      try {
        await client.hello({ machine: "laptop", claim: { handle: "cli", harness: "cli" } });
        await client.result("subscribe", { topic: `${account}/#c` });
        expect((await client.result<{ topics: { topic: string; subscribed: boolean }[] }>("topics")).topics).toMatchObject([
          { topic: `${account}/#c`, subscribed: true },
        ]);
        expect((await client.call("send", { to: `${account}/#c`, body: "x" })).error?.data?.code).toBe("invalid_params");
        expect((await client.call("subscribe", { topic: "local/#c" })).error?.data?.code).toBe("not_found");
        const sent = await client.result<Published>("publish", { topic: `${account}/#c`, body: "from a client" });
        expect(sent).toMatchObject({ reached: 1 });
        await waitFor(() => deliveries(a, sent.id)[0], "boss delivery");
        expect(await topic(a, "boss", "topic_rm", { topic: `${account}/#c` })).toEqual({ removed: `${account}/#c` });
        expect((await client.call("publish", { topic: `${account}/#c`, body: "gone" })).error?.data?.code).toBe("not_found");
      } finally {
        await client.close();
      }
    });
  });

  test("two direct clients of one machine pass the hub's scope decision, which only a broker's machine skips", async () => {
    await fixture(target, async ({ account, token, bridge }) => {
      await bridge("a", [view("boss")]);
      const one = await Wire.connect(target.url, token);
      const two = await Wire.connect(target.url, token);
      try {
        await one.hello({ machine: "laptop", claim: { handle: "c1", harness: "cli" } });
        await two.hello({ machine: "laptop", claim: { handle: "c2", harness: "cli", in: ["ep:nobody"] } });
        await one.result("topic_create", { topic: `${account}/#d`, open: "org" });
        await two.result("subscribe", { topic: `${account}/#d` });
        expect(await one.result<Published>("publish", { topic: `${account}/#d`, body: "x" })).toMatchObject({ reached: 0, refused: 1 });
      } finally {
        await Promise.all([one.close(), two.close()]);
      }
    });
  });

  test("a scoped token's bridge cannot act as its machine's human on topics", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const human = {
        ...view("x"),
        address: "me/",
        kind: "human",
        harness: null,
        tree: null,
        parent_ep: null,
        depth: null,
        incarnation: null,
        wake: undefined,
      };
      const full = await bridge("a", [view("boss"), human]);
      await topic(full, "boss", "topic_create", { topic: `${account}/#h` });
      const { token: scoped } = await target.mint(account, "member-a");
      const wire = await Wire.connect(target.url, scoped);
      try {
        await wire.hello({ machine: "b", bridge: true, topics: true });
        await wire.result("mirror", { endpoints: [human], full: true });
        for (const [method, params] of [
          ["topics", {}],
          ["topic_rm", { topic: `${account}/#h` }],
        ] as const)
          expect((await wire.call("topic_forward", { from: "", tty: true, method, params })).error?.data?.code).toBe("unauthorized");
        expect(await topic(full, "", "topic_open", { topic: `${account}/#h`, to: "org" }, { tty: true })).toMatchObject({ access: "org" });
      } finally {
        await wire.close();
      }
    });
  });

  test("a topic created by a machine's human is owned by and subscribes that human, and a send or a forward to a topic is refused", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const human = {
        ...view("x"),
        address: "me/",
        kind: "human",
        harness: null,
        tree: null,
        parent_ep: null,
        depth: null,
        incarnation: null,
        wake: undefined,
      };
      const a = await bridge("a", [view("boss"), human]);
      expect(await topic(a, "", "topic_create", { topic: `${account}/#mine`, open: "org" }, { tty: true })).toMatchObject({
        owner: `${account}/a/`,
        subscribed: true,
      });
      const sent = (await topic(a, "boss", "publish", { topic: `${account}/#mine`, body: "to the human" })) as Published;
      expect(sent).toMatchObject({ reached: 1 });
      await waitFor(() => deliveries(a, sent.id).find((d) => d.endpoint === "a/"), "human delivery");
      expect((await a.call("forward", { from: "boss", params: { to: `${account}/#mine`, body: "x" } })).error?.data?.code).toBe("invalid_params");
      expect(
        (await a.call("topic_forward", { from: "boss", method: "publish", params: { topic: `${account}/#mine`, body: "x", attachments: [] } })).error?.data
          ?.code,
      ).toBe("invalid_params");
    });
  });

  test("a bridge that stops saying topics loses its endpoints' queued topic mail and subscriptions", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const a = await bridge("a", [view("boss")]);
      const b = await bridge("b", [view("peer")]);
      await topic(a, "boss", "topic_create", { topic: `${account}/#q`, open: "org" });
      await topic(b, "peer", "subscribe", { topic: `${account}/#q` });
      await b.close();
      const sent = (await topic(a, "boss", "publish", { topic: `${account}/#q`, body: "queued" })) as Published;
      expect(sent.reached + sent.queued).toBe(1);
      const old = await bridge("b", [view("peer")], false);
      await Bun.sleep(300);
      expect(deliveries(old, sent.id)).toEqual([]);
      expect((await topic(a, "boss", "topics", { topic: `${account}/#q` })).topics).toMatchObject([{ subscribers: 1 }]);
    });
  });

  test("a mirror that moves a subscriber out of the owner's tree drops its subscription at once, presence changing with it", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const a = await bridge("a", [view("boss"), view("w", { tree: "boss", parent_ep: "boss", depth: 1 })]);
      await topic(a, "boss", "topic_create", { topic: `${account}/#tree`, open: "tree" });
      await topic(a, "w", "subscribe", { topic: `${account}/#tree` });
      expect((await topic(a, "boss", "topics", { topic: `${account}/#tree` })).topics).toMatchObject([{ subscribers: 2 }]);
      await a.result("mirror", { endpoints: [view("w", { presence: "idle", incarnation: "w.2" })], full: false });
      expect((await topic(a, "boss", "topics", { topic: `${account}/#tree` })).topics).toMatchObject([{ subscribers: 1 }]);
    });
  });

  test("a subscriber moved out of the owner's tree and back stays unsubscribed", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const child = { tree: "boss", parent_ep: "boss", depth: 1 };
      const a = await bridge("a", [view("boss"), view("w", child)]);
      await topic(a, "boss", "topic_create", { topic: `${account}/#tree`, open: "tree" });
      await topic(a, "w", "subscribe", { topic: `${account}/#tree` });
      await a.result("mirror", { endpoints: [view("w")], full: false });
      await a.result("mirror", { endpoints: [view("w", child)], full: false });
      expect((await topic(a, "boss", "topics", { topic: `${account}/#tree` })).topics).toMatchObject([{ subscribers: 1 }]);
    });
  });

  test("a verified human's retained publish replays to an endpoint whose rules leave out everyone but the human", async () => {
    await fixture(target, async ({ account, token, bridge }) => {
      const a = await bridge("a", [view("w", { rules: { in: ["ep:nobody"] } })]);
      const human = await Wire.connect(target.url, token);
      try {
        await human.hello({ machine: "desk", human: true, tty: true });
        await human.result("topic_create", { topic: `${account}/#orders`, open: "org", retain: 2 });
        await human.result("publish", { topic: `${account}/#orders`, body: "go" });
        expect(await topic(a, "w", "subscribe", { topic: `${account}/#orders`, replay: true })).toMatchObject({ replayed: 1 });
      } finally {
        await human.close();
      }
    });
  });

  test("a topic delivery carries no relation, and an agent client's log shows no topic it may not see", async () => {
    await fixture(target, async ({ account, token, bridge }) => {
      const a = await bridge("a", [view("boss"), view("w", { tree: "boss", parent_ep: "boss", depth: 1 })]);
      await topic(a, "boss", "topic_create", { topic: `${account}/#secret` });
      await topic(a, "boss", "topic_create", { topic: `${account}/#shared`, open: "org" });
      await topic(a, "w", "subscribe", { topic: `${account}/#secret` });
      const sent = (await topic(a, "boss", "publish", { topic: `${account}/#secret`, body: "to the tree" })) as Published;
      const got = await waitFor(() => deliveries(a, sent.id).find((d) => d.endpoint === "a/w"), "child delivery");
      expect((got.message.from as { rel?: string }).rel).toBeUndefined();
      const client = await Wire.connect(target.url, token);
      try {
        await client.hello({ machine: "laptop", claim: { handle: "cli", harness: "cli" } });
        await client.result("title", { text: "fix #123" });
        const text = JSON.stringify((await client.result<{ rows: unknown[] }>("log", { limit: 1000 })).rows);
        expect(text).toContain("#shared");
        expect(text).toContain("fix #123");
        expect(text).not.toContain("#secret");
      } finally {
        await client.close();
      }
    });
  });

  test("the machine's human without a terminal changes no topic", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const human = {
        ...view("x"),
        address: "me/",
        kind: "human",
        harness: null,
        tree: null,
        parent_ep: null,
        depth: null,
        incarnation: null,
        wake: undefined,
      };
      const a = await bridge("a", [view("boss"), human]);
      await topic(a, "boss", "topic_create", { topic: `${account}/#t` });
      for (const [method, params] of [
        ["topic_open", { to: "all" }],
        ["topic_add", { endpoint: "a/boss" }],
        ["topic_rm", {}],
      ] as const) {
        const frame = await a.call("topic_forward", { from: "", method, params: { topic: `${account}/#t`, ...params }, tty: false });
        expect(frame.error?.data?.code).toBe("scope_refused");
      }
      expect(await topic(a, "", "topic_open", { topic: `${account}/#t`, to: "org" }, { tty: true })).toMatchObject({ access: "org" });
    });
  });

  test("a bridge that withdraws topics and comes back has no subscriptions left", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const a = await bridge("a", [view("boss")]);
      const b = await bridge("b", [view("peer")]);
      await topic(a, "boss", "topic_create", { topic: `${account}/#w`, open: "org", subscribe: false });
      await topic(b, "peer", "subscribe", { topic: `${account}/#w` });
      await b.close();
      const old = await bridge("b", [view("peer")], false);
      await old.close();
      const again = await bridge("b", [view("peer")]);
      const sent = (await topic(a, "boss", "publish", { topic: `${account}/#w`, body: "after" })) as Published;
      expect(sent.reached + sent.queued).toBe(0);
      await Bun.sleep(200);
      expect(deliveries(again, sent.id)).toEqual([]);
    });
  });

  test("a narrow-only shell forwarded by a bridge does not open a topic", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const a = await bridge("a", [view("boss")]);
      await topic(a, "boss", "topic_create", { topic: `${account}/#n` });
      expect(
        (await a.call("topic_forward", { from: "boss", narrow: true, method: "topic_open", params: { topic: `${account}/#n`, to: "org" } })).error?.data?.code,
      ).toBe("scope_refused");
      expect(await topic(a, "boss", "topic_open", { topic: `${account}/#n`, to: "org" })).toMatchObject({ access: "org" });
    });
  });
});

describe.each(targetNames)("%s hub topic limits", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  if (!topicHubs.has(name)) {
    test.todo("topic limits on this hub");
    return;
  }
  const limited = async (limits: Record<string, number>, run: Parameters<typeof fixture>[1]) => {
    const target = new ProcessTarget(name);
    await target.start(limits);
    try {
      await fixture(target, run);
    } finally {
      await target.stop();
    }
  };

  test("a publish counts once toward its tree's rate, and a tree past it publishes no more", async () => {
    await limited({ treePerMinute: 3 }, async ({ account, bridge }) => {
      const a = await bridge("a", [view("boss")]);
      const handles = ["s1", "s2", "s3", "s4"];
      const b = await bridge(
        "b",
        handles.map((h) => view(h)),
      );
      await topic(a, "boss", "topic_create", { topic: `${account}/#rate`, open: "org", subscribe: false });
      for (const h of handles) await topic(b, h, "subscribe", { topic: `${account}/#rate` });
      for (let i = 0; i < 3; i++) expect(await topic(a, "boss", "publish", { topic: `${account}/#rate`, body: `p${i}` })).toMatchObject({ reached: 4 });
      const refused = await a.call("topic_forward", { from: "boss", method: "publish", params: { topic: `${account}/#rate`, body: "past" } });
      expect(refused.error?.data?.code).toBe("loop_guard");
    });
  }, 30000);

  test("a publish that reaches no one still counts toward its tree's rate", async () => {
    await limited({ treePerMinute: 2 }, async ({ account, bridge }) => {
      const a = await bridge("a", [view("boss")]);
      await topic(a, "boss", "topic_create", { topic: `${account}/#empty`, subscribe: false });
      for (let i = 0; i < 2; i++) expect(await topic(a, "boss", "publish", { topic: `${account}/#empty`, body: `p${i}` })).toMatchObject({ reached: 0 });
      const refused = await a.call("topic_forward", { from: "boss", method: "publish", params: { topic: `${account}/#empty`, body: "past" } });
      expect(refused.error?.data?.code).toBe("loop_guard");
    });
  }, 30000);

  test("a publish is refused once the account holds its cap of stored bytes", async () => {
    await limited({ storedBytes: 1500 }, async ({ account, bridge }) => {
      const a = await bridge("a", [view("boss")]);
      await topic(a, "boss", "topic_create", { topic: `${account}/#full`, open: "org", subscribe: false });
      const body = "x".repeat(1000);
      expect(await topic(a, "boss", "publish", { topic: `${account}/#full`, body })).toMatchObject({ reached: 0 });
      const refused = await a.call("topic_forward", { from: "boss", method: "publish", params: { topic: `${account}/#full`, body } });
      expect(refused.error?.data?.code).toBe("too_large");
    });
  }, 30000);
});

describe.each(targetNames.filter((name) => name === "ts" || name.startsWith("rust-")))("%s topics between linked brokers", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  const target = new ProcessTarget(name);
  const machines: Machine[] = [];
  beforeAll(async () => {
    ensureBuilt();
    await target.start();
  }, 180_000);
  afterAll(async () => {
    for (const machine of machines) await machine.stop();
    await target.stop();
  });

  test("an agent on one machine publishes to an org topic and agents on both machines get it", async () => {
    const account = `topic-${crypto.randomUUID().slice(0, 8)}`;
    const { token } = await target.mint(account, "member-a", { device: true });
    const desk = new Machine("desk", target, token);
    const lab = new Machine("lab", target, token);
    machines.push(desk, lab);
    await Promise.all([desk.start(), lab.start()]);
    await Promise.all([desk.linked(), lab.linked()]);
    const boss = await desk.claim("boss");
    const helper = await desk.claim("helper");
    const remote = await lab.claim("remote");
    const news = `${account}/#news`;
    const eventually = <T>(call: () => Promise<T>, what: string) =>
      waitFor(
        async () =>
          await call().then(
            (value) => ({ value }),
            () => undefined,
          ),
        what,
      ).then((done) => done.value);
    expect(await eventually(() => boss.request("topic_create", { topic: news, open: "org" }), "boss creates")).toMatchObject({ topic: news });
    await eventually(() => remote.request("subscribe", { topic: news }), "remote subscribes");
    await eventually(() => helper.request("subscribe", { topic: news }), "helper subscribes");
    expect(await boss.request<Published>("publish", { topic: news, body: "across" })).toMatchObject({ reached: 2, refused: 0 });
    const there = await waitFor(async () => (await lab.inbox("remote", true)).find((m) => m.body.text === "across"), "remote inbox");
    expect(there).toMatchObject({ via: news, to: news });
    expect(there.from.address).toContain("/desk/boss");
    const here = await waitFor(async () => (await desk.inbox("helper", true)).find((m) => m.body.text === "across"), "helper inbox");
    expect(here).toMatchObject({ via: news });
    expect((await boss.request<{ topics: { topic: string }[] }>("topics")).topics.map((t) => t.topic)).toContain(news);
    const kid = await desk.child(boss, "kid");
    await kid.request("rules_set", { in: ["ep:nobody"] });
    await eventually(() => kid.request("subscribe", { topic: news }), "kid subscribes");
    const toKid = await boss.request<Published>("publish", { topic: news, body: "to my child" });
    const got = await waitFor(
      async () => (await kid.request<{ messages: { id: string; via?: string }[] }>("inbox")).messages.find((m) => m.id === toKid.id),
      "kid inbox",
    );
    expect(got).toMatchObject({ via: news });
    await boss.request("rules_set", { in: ["ep:helper"] });
    await lab.json(["reply", there.id, "answer from lab", "--as", "remote"]);
    const answer = await waitFor(async () => (await desk.inbox("boss", true)).find((m) => m.body.text === "answer from lab"), "reply to the publisher");
    expect(answer.reply_to).toBe(there.id);
    mkdirSync(join(desk.env.XDG_CONFIG_HOME!, "scp"), { recursive: true });
    writeFileSync(join(desk.env.XDG_CONFIG_HOME!, "scp", "policy.json"), JSON.stringify({ rules: [{ match: "ep:boss", send_to: ["ep:helper"] }] }));
    await waitFor(
      async () =>
        (await boss.request("publish", { topic: news, body: "limited" }).then(
          () => "ok",
          (e: { code?: string }) => e.code,
        )) === "policy_refused",
      "send_to refuses a global publish",
    );
    writeFileSync(join(desk.env.XDG_CONFIG_HOME!, "scp", "policy.json"), "{ broken");
    await waitFor(
      async () =>
        (await helper.request("publish", { topic: news, body: "broken" }).then(
          () => "ok",
          (e: { code?: string }) => e.code,
        )) === "policy_refused",
      "a broken policy refuses a global publish",
    );
    writeFileSync(join(desk.env.XDG_CONFIG_HOME!, "scp", "policy.json"), JSON.stringify({ rules: [] }));
    expect(await boss.request("topic_create", { topic: "local/#mine" })).toMatchObject({ topic: "local/#mine" });
    expect((await boss.request<{ topics: { topic: string }[] }>("topics")).topics.map((t) => t.topic).sort()).toEqual([news, "local/#mine"].sort());
  });

  test("a broker linked to a hub without topics refuses global topics and keeps local ones", async () => {
    const old = new ProcessTarget(name);
    await old.start({}, {}, ["--no-topics"]);
    try {
      const account = `topic-${crypto.randomUUID().slice(0, 8)}`;
      const { token } = await old.mint(account, "member-a", { device: true });
      const desk = new Machine("desk", old, token);
      machines.push(desk);
      await desk.start();
      await desk.linked();
      const boss = await desk.claim("boss");
      const code = (call: Promise<unknown>) =>
        call.then(
          () => "ok",
          (error: { code?: string }) => error.code ?? "error",
        );
      for (const [method, params] of [
        ["topic_create", { topic: `${account}/#news` }],
        ["subscribe", { topic: `${account}/#news` }],
        ["publish", { topic: `${account}/#news`, body: "x" }],
      ] as const)
        expect(await code(boss.request(method, params))).toBe("unavailable");
      expect(await boss.request("topic_create", { topic: "local/#here" })).toMatchObject({ topic: "local/#here" });
      expect((await boss.request<{ topics: { topic: string }[] }>("topics")).topics.map((t) => t.topic)).toEqual(["local/#here"]);
    } finally {
      for (const machine of machines.splice(0)) await machine.stop();
      await old.stop();
    }
  });
});
