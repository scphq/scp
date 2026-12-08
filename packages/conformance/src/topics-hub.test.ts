import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { machineBrokers } from "./environment";
import { ensureBuilt, Machine } from "./machines";
import { enabled, ProcessTarget, type Target, targetNames, waitFor } from "./targets";
import { Wire } from "./wire";

/** the hubs that serve topics so far; the others list the scenarios as todo */
const topicHubs = new Set(["ts", "hosted"]);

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

describe.each(targetNames.filter((name) => name === "ts"))("%s topics between linked brokers", (name) => {
  if (machineBrokers) {
    test.todo("native brokers forward global topics");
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
