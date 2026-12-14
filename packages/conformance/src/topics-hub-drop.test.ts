import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { type Delivered, delivered, scenarioOn, view } from "./scenarios";
import { enabled, ProcessTarget, targetNames, waitFor } from "./targets";
import type { Wire } from "./wire";

const deliveries = (wire: Wire) => wire.notifications("deliver") as Delivered[];
const ids = (wire: Wire) => deliveries(wire).map((d) => d.message.id);
const drops = async (wire: Wire) => {
  const { rows } = await wire.result<{ rows: { event: string; detail: unknown }[] }>("log", { limit: 1000 });
  return rows.filter((row) => row.event === "topic_mail_dropped").map((row) => row.detail);
};

async function fixture(
  target: ProcessTarget,
  run: (owner: Wire, account: string, bridge: (topics: boolean) => Promise<Wire>, connect: (account: string) => Promise<Wire>) => Promise<void>,
) {
  await scenarioOn(target, async ({ connect }) => {
    const account = `drop-${crypto.randomUUID().slice(0, 8)}`;
    const owner = await connect(account);
    await owner.hello({ machine: "desk", human: true, tty: true });
    const bridge = async (topics: boolean) => {
      const wire = await connect(account);
      await wire.hello({ machine: "lab", bridge: true, objectives: true, ...(topics ? { topics: true } : {}) });
      await wire.result("mirror", { endpoints: [view("worker", { incarnation: "worker.1" })], full: true });
      await wire.result("subscribe", { after: 0 });
      return wire;
    };
    await run(owner, account, bridge, connect);
  });
}

async function assign(owner: Wire, account: string) {
  await owner.result("obj_space_create", { slug: "work", key: "WORK", access: "org_write" });
  return owner.result<{ id: string }>("obj_create", {
    space: `${account}/work`,
    kind: "issue",
    title: "decide",
    agent: `${account}/lab/worker`,
  });
}

async function objectives(owner: Wire, account: string, worker: Wire) {
  const { id } = await assign(owner, account);
  const via = `${account}/#obj.work.1`;
  const status = await waitFor(() => deliveries(worker).find((d) => d.message.obj?.type === "assigned"), "assignment");
  expect(status).toMatchObject({ endpoint: "lab/worker", message: { kind: "status", via } });
  const ask = await owner.result<{ message: string }>("obj_ask", { item: id, text: "A or B?" });
  expect(await delivered(worker, ask.message)).toMatchObject({ endpoint: "lab/worker", message: { kind: "request", via, obj: { type: "asked" } } });
  return [status.message.id, ask.message];
}

async function subscribe(owner: Wire, account: string, worker: Wire) {
  const topic = `${account}/#news`;
  await owner.result("topic_create", { topic, open: "org", subscribe: false });
  await worker.result("topic_forward", { from: "worker", method: "subscribe", params: { topic } });
  return topic;
}

describe.each(targetNames)("%s hub topic mail on reconnect", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  const target = new ProcessTarget(name);
  beforeAll(() => target.start(), 20000);
  afterAll(() => target.stop());

  test("a bridge without topics drops a direct client's publish and subscription once, and adoption decides whether its assignment and ask survive", async () => {
    await fixture(target, async (owner, account, bridge, connect) => {
      const client = await connect(account);
      await client.hello({ machine: "lab", claim: { handle: "worker", harness: "cli" } });
      const topic = `${account}/#news`;
      await owner.result("topic_create", { topic, open: "org", subscribe: false });
      await client.result("subscribe", { topic });
      const sent = await owner.result<{ id: string }>("publish", { topic, body: "news" });
      const { id } = await assign(owner, account);
      const ask = await owner.result<{ message: string }>("obj_ask", { item: id, text: "A or B?" });
      const { messages } = await client.result<{ messages: Delivered["message"][] }>("inbox");
      expect(messages).toMatchObject([{ id: sent.id, via: topic }, { obj: { type: "assigned" } }, { id: ask.message, obj: { type: "asked" } }]);
      await client.close();

      const assignmentAndAsk = [messages[1]!.id, ask.message];
      const afterAdoption: Record<string, string[]> = {
        ts: [],
        hosted: [],
        "rust-sqlite": assignmentAndAsk,
        "rust-pg": assignmentAndAsk,
        docker: assignmentAndAsk,
      };
      const expected = afterAdoption[name];
      if (!Array.isArray(expected)) throw new Error(`Missing adoption expectation for target ${name}`);
      for (let i = 0; i <= 10; i++) {
        const back = await bridge(false);
        if (expected.length > 0) await waitFor(() => deliveries(back).length >= expected.length, `${name} objectives replay`);
        expect(await owner.result("topics", { topic })).toMatchObject({ topics: [{ subscribers: 0 }] });
        expect(await drops(owner)).toEqual([{ machine: "lab", deliveries: 1, subscriptions: 1 }]);
        expect(ids(back)).toEqual(expected);
        await back.close();
      }
    });
  }, 20000);

  test("a bridge that never served topics replays its unacked assignment and ask on all ten reconnects", async () => {
    await fixture(target, async (owner, account, bridge) => {
      let worker = await bridge(false);
      const pending = await objectives(owner, account, worker);
      for (let i = 0; i < 10; i++) {
        await worker.close();
        worker = await bridge(false);
        expect(ids(worker)).toEqual(pending);
      }
      expect(await drops(owner)).toEqual([]);
    });
  }, 20000);

  test("withdrawing topics drops only a publish and its subscription once, keeping objectives and mail with a nested via", async () => {
    await fixture(target, async (owner, account, bridge) => {
      const worker = await bridge(true);
      const topic = await subscribe(owner, account, worker);
      const sent = await owner.result<{ id: string }>("publish", { topic, body: "news" });
      expect((await delivered(worker, sent.id)).message.via).toBe(topic);
      const pending = await objectives(owner, account, worker);
      const attachment = { kind: "path", path: "/report", via: topic } as const;
      const direct = await owner.result<{ id: string }>("send", {
        to: "lab/worker",
        body: JSON.stringify({ via: topic }),
        mime: "application/json",
        attachments: [attachment],
      });
      const { message } = await delivered(worker, direct.id);
      expect(message.via).toBeUndefined();
      expect(JSON.parse(message.body.text)).toEqual({ via: topic });
      if (name.startsWith("rust-")) expect(message.attachments).toEqual([attachment]);
      pending.push(direct.id);
      await worker.close();

      const same = await bridge(true);
      expect(ids(same)).toEqual([sent.id, ...pending]);
      expect(await drops(owner)).toEqual([]);
      await same.close();
      for (let i = 0; i < 2; i++) {
        const back = await bridge(false);
        expect(ids(back)).toEqual(pending);
        expect(await owner.result("topics", { topic })).toMatchObject({ topics: [{ subscribers: 0 }] });
        expect(await drops(owner)).toEqual([{ machine: "lab", deliveries: 1, subscriptions: 1 }]);
        await back.close();
      }
    });
  }, 20000);

  test("withdrawing topics logs a subscription alone and skips an empty drop", async () => {
    await fixture(target, async (owner, account, bridge) => {
      const worker = await bridge(true);
      await subscribe(owner, account, worker);
      await worker.close();
      await (await bridge(false)).close();
      expect(await drops(owner)).toEqual([{ machine: "lab", deliveries: 0, subscriptions: 1 }]);
      await (await bridge(true)).close();
      await bridge(false);
      expect(await drops(owner)).toEqual([{ machine: "lab", deliveries: 0, subscriptions: 1 }]);
    });
  });

  test.skipIf(name === "hosted")(
    "a publish from a contact counts as one delivery with no local subscription",
    async () => {
      await fixture(target, async (owner, account, bridge, connect) => {
        const worker = await bridge(true);
        const source = await connect("peer");
        await source.hello({ machine: "desk", bridge: true, topics: true });
        await source.result("mirror", { endpoints: [view("source")], full: true });
        await target.contact("invite", "peer", account);
        await target.contact("accept", account, "peer");
        const topic = "peer/#news";
        await source.result("topic_forward", { from: "source", method: "topic_create", params: { topic, open: "all" } });
        await worker.result("topic_forward", { from: "worker", method: "subscribe", params: { topic } });
        const sent = await source.result<{ id: string }>("topic_forward", { from: "source", method: "publish", params: { topic, body: "news" } });
        expect((await delivered(worker, sent.id)).message.via).toBe(topic);
        await worker.close();
        expect(ids(await bridge(false))).toEqual([]);
        expect(await drops(owner)).toEqual([{ machine: "lab", deliveries: 1, subscriptions: 0 }]);
      });
    },
    20000,
  );
});
