import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { agent, marker, ReviewWorld, type Session } from "./objectives/review-world";
import { result } from "./objectives/targets";
import { enabled, ProcessTarget, targetNames, waitFor } from "./targets";

const paths = ["hello", "disconnect", "first mirror after leave"] as const;
const hello = { machine: "desk", bridge: true, topics: true, objectives: true };
const claim = { machine: "desk", claim: { handle: "lead", harness: "cli" } };
type Mail = { id: string; kind: string; obj?: { item: string; type: string } };
type Delivery = { seq: number; endpoint: string; message: Mail };

async function assignAndAsk(world: ReviewWorld, owner: Session["client"]) {
  const space = await owner.spaceCreate({ slug: "work", key: "WORK", access: "private" });
  const address = `${world.account}/desk/lead`;
  await owner.spaceMember({ space: space.id, principal: address, role: "member" });
  const item = await owner.create({ space: space.id, kind: "issue", title: "Private assignment", agent: address });
  const ask = await owner.ask(item.id, "Private question");
  expect(ask.message).toBeString();
  return { space, address, item, ask };
}

async function mailDrops(socket: Session["socket"]) {
  const { rows } = result(await socket.call("log")) as { rows: { event: string; endpoint: string | null; detail: unknown }[] };
  return rows.filter((row) => row.event === "objectives_mail_dropped").map(({ endpoint, detail }) => ({ endpoint, detail }));
}

async function waitForRevocation(socket: Session["socket"]) {
  await waitFor(async () => {
    const { machines } = result(await socket.call("machines")) as { machines: { name: string; kind: string }[] };
    return machines.some((m) => m.name === "desk" && m.kind === "revoked");
  }, "desk revocation");
}

async function adoption(world: ReviewWorld, path: (typeof paths)[number], mode: "same" | "changed" | "unknown" | "removed") {
  const change = mode === "changed";
  const native = world.target!.name.startsWith("rust-");
  const m = await world.device("m");
  const n = await world.device("n");
  const { socket: direct } = await world.session(m, claim);
  const { client: owner, socket: sender } = await world.session(m, { machine: "source", human: true, tty: true });
  const frames = change ? await world.dashboard(n) : [];
  const { space, address, item, ask } = await assignAndAsk(world, owner);
  const { messages } = result(await direct.call("inbox")) as { messages: Mail[] };
  expect(messages).toMatchObject([
    { kind: "status", obj: { type: "assigned", item: item.id } },
    { id: ask.message, kind: "request", obj: { type: "asked", item: item.id } },
  ]);
  if (mode === "unknown") {
    const { id } = result(await direct.call("whoami")) as { id: string };
    await world.target!.seedReview(world.account, { kind: "unknown-claim", endpoint: id });
  }
  if (path === "first mirror after leave") result(await direct.call("leave"));
  if (path !== "disconnect") await direct.close();
  if (mode === "removed") await owner.spaceMember({ space: space.id, principal: address, remove: true });
  await expect(world.session(n, hello)).rejects.toMatchObject({ data: { code: "unauthorized" } });
  if (change) {
    // A real rebind clears mail before adoption. Seed the two identities independently.
    const other = await world.session(n, { machine: "other", claim: { handle: "fixture" } });
    await other.socket.close();
    await world.seed({ kind: "adoption", machine: "desk", replacement: "other" });
  }
  let { socket } = await world.session(change ? n : m, hello);
  const deliveries = () => socket.frames.filter((frame) => frame.method === "deliver").map((frame) => frame.params as Delivery);
  const subscribe = () => socket.call("subscribe", { after: 0 }).then(result);
  if (path === "disconnect") {
    expect(await subscribe()).toMatchObject({ replayed: 0 });
    await direct.close();
    if (native && change) {
      // The old client's binding cannot adopt for the replacement bridge until another hello.
      expect(await subscribe()).toMatchObject({ replayed: 0 });
      expect(deliveries()).toEqual([]);
      await socket.close();
      socket = (await world.session(n, hello)).socket;
      await subscribe();
    } else {
      await waitFor(
        async () => deliveries().some((d) => d.message.id === ask.message) || (await mailDrops(sender)).length > 0,
        "adoption on direct disconnect",
      );
    }
  }
  result(await socket.call("mirror", { endpoints: [agent("lead")], full: true }));
  if (path !== "disconnect") await subscribe();
  if (change) {
    for (const method of ["message", "inbox"]) expect((await socket.call(method, { id: ask.message })).error?.data.code).toBe("method_not_found");
    const { client: reader } = await world.session(n, { observe: true });
    await expect(reader.get(item.id)).rejects.toMatchObject({ data: { code: "not_found" } });
    expect(await reader.inbox()).toMatchObject({ notifications: [], unread: 0 });
    await owner.update(item.id, { title: "After adoption" });
    const shared = await owner.spaceCreate({ slug: "shared", key: "SHARED", access: "org_read" });
    const visible = await owner.create({ space: shared.id, kind: "issue", title: "Visible" });
    await waitFor(() => JSON.stringify(frames).includes(visible.id), "visible event after adoption");
    const snapshot = result(await socket.call("watch"));
    const visibleText = JSON.stringify([frames, snapshot]);
    for (const value of [item.id, item.short_id, item.title, "Private question", "After adoption"]) expect(visibleText).not.toContain(value);
  }
  return { socket, deliveries, messages, subscribe, owner, space, address, drops: await mailDrops(sender) };
}

for (const name of targetNames) {
  describe(`${name} objectives adoption`, () => {
    if (!enabled(name)) {
      test.skip("requires SCP_RELAY_BIN");
      return;
    }
    const target = new ProcessTarget(name);
    const worldForTest = () => new ReviewWorld(name === "hosted" ? "hosted" : "hub", target);
    beforeAll(() => target.start({}, {}, [], { SCP_TEST_HOOKS: "1", SCP_TEST_HOST_WRITE_FAILS: marker }), 20000);
    afterAll(() => target.stop());
    // The container cannot seed a missing claim member or replace a binding directly.
    for (const [mode, drop, outcome] of [
      ["same", false, "keeps mail for the same known member"],
      ["unknown", false, "keeps mail for an unknown member on an unchanged binding"],
      ["unbound", true, "drops mail for an unknown member without the original binding"],
      ["changed", true, "drops mail for a different known member"],
    ] as const) {
      if (name === "docker" && mode !== "same") continue;
      test(`direct re-claim ${outcome}`, async () => {
        const world = worldForTest();
        try {
          const member = await world.device("m");
          const { socket: direct } = await world.session(member, claim);
          const { id } = result(await direct.call("whoami")) as { id: string };
          const { client, socket: sender } = await world.session(member, { machine: "source", human: true, tty: true });
          const { address } = await assignAndAsk(world, client);
          const { messages } = result(await direct.call("inbox")) as { messages: Mail[] };
          expect(messages.map((m) => m.obj?.type)).toEqual(["assigned", "asked"]);
          await direct.close();
          await waitFor(async () => {
            const { endpoints } = result(await sender.call("list", { all: true })) as { endpoints: { id: string; presence: string }[] };
            return endpoints.some((e) => e.id === id && e.presence === "offline");
          }, "direct claimant offline");
          if (mode === "unknown" || mode === "unbound") await target.seedReview(world.account, { kind: "unknown-claim", endpoint: id });
          if (mode === "unbound") await world.seed({ kind: "unbound", machine: "desk" });
          const next = mode === "changed" ? await world.device("n") : member;
          if (mode === "changed") {
            const other = await world.session(next, { machine: "other", claim: { handle: "fixture" } });
            await other.socket.close();
            await world.seed({ kind: "adoption", machine: "desk", replacement: "other" });
          }
          const { socket } = await world.session(next, claim);
          expect(result(await socket.call("whoami"))).toMatchObject({ id });
          const inbox = result(await socket.call("inbox")) as { messages: Mail[] };
          expect(inbox.messages.map((m) => m.id)).toEqual(drop ? [] : messages.map((m) => m.id));
          expect(await mailDrops(sender)).toEqual(drop ? [{ endpoint: address, detail: { deliveries: 2, reason: "reclaim" } }] : []);
        } finally {
          await world.close();
        }
      }, 20000);
    }

    for (const path of name === "docker" ? [] : paths) {
      for (const [mode, drop, outcome] of [
        ["same", false, "delivers the assignment and ask once for the same controller"],
        ["changed", true, "withholds private mail from a different controller"],
        ["unknown", false, "replays mail for an unknown controller on an unchanged binding"],
      ] as const) {
        test(`${path} ${outcome}`, async () => {
          const world = worldForTest();
          try {
            const { deliveries, messages, socket, subscribe, drops, address } = await adoption(world, path, mode);
            expect(drops).toEqual(drop ? [{ endpoint: address, detail: { deliveries: 2, reason: "adoption" } }] : []);
            const received = deliveries();
            const expected = drop ? [] : messages;
            expect(received.map((d) => [d.endpoint, d.message.kind, d.message.id])).toEqual(expected.map((m) => ["desk/lead", m.kind, m.id]));
            if (received.length) expect(result(await socket.call("ack", { seqs: received.map((d) => d.seq) }))).toEqual({ acked: expected.length });
            expect(await subscribe()).toMatchObject({ replayed: 0 });
            expect(deliveries()).toHaveLength(expected.length);
          } finally {
            await world.close();
          }
        }, 20000);
      }
    }

    test("a different member's re-claim and bridge receive only ordinary mail after revocation", async () => {
      const world = worldForTest();
      try {
        const owner = await world.device("m");
        const member = await world.device("n");
        const { socket: direct } = await world.session(member, claim);
        const { id } = result(await direct.call("whoami")) as { id: string };
        await direct.close();
        const { client, socket: sender } = await world.session(member, { machine: "source", human: true, tty: true });
        const { item, address } = await assignAndAsk(world, client);
        const plain = result(await sender.call("send", { to: "desk/lead", body: "ordinary" })) as { id: string };
        expect(result(await sender.call("snapshot"))).toMatchObject({ unread: { [address]: 3 } });
        await world.revoke(member);
        const { socket: observer } = await world.session(owner, { observe: true });
        await waitForRevocation(observer);
        const drops = await mailDrops(observer);
        expect(drops).toEqual([{ endpoint: address, detail: { deliveries: 2, reason: "reclaim" } }]);

        const next = await world.session(owner, claim);
        expect(result(await next.socket.call("whoami"))).toMatchObject({ id });
        expect((await next.client.get(item.id)).id).toBe(item.id);
        const { messages } = result(await next.socket.call("inbox")) as { messages: Mail[] };
        await next.socket.close();
        const { socket: bridge } = await world.session(owner, hello);
        result(await bridge.call("mirror", { endpoints: [agent("lead")], full: true }));
        result(await bridge.call("subscribe", { after: 0 }));
        const replay = bridge.frames.filter((frame) => frame.method === "deliver").map((frame) => (frame.params as Delivery).message.id);
        expect({ direct: messages.map((m) => m.id), bridge: replay }).toEqual({ direct: [plain.id], bridge: [plain.id] });
        expect(await mailDrops(observer)).toEqual(drops);
      } finally {
        await world.close();
      }
    }, 20000);

    test("a replacement bridge receives only ordinary mail for a revoked machine's mirrored agent", async () => {
      const world = worldForTest();
      try {
        const owner = await world.device("m");
        const member = await world.device("n");
        const { socket: original } = await world.session(member, hello);
        const mirror = { endpoints: [agent("lead")], full: true };
        result(await original.call("mirror", mirror));
        const { client, socket: sender } = await world.session(owner, { machine: "source", human: true, tty: true });
        const { address } = await assignAndAsk(world, client);
        const plain = result(await sender.call("send", { to: "desk/lead", body: "ordinary" })) as { id: string };
        expect(result(await sender.call("snapshot"))).toMatchObject({ unread: { [address]: 3 } });
        await world.revoke(member);
        await waitForRevocation(sender);
        const drops = await mailDrops(sender);
        const { socket: bridge } = await world.session(owner, hello);
        result(await bridge.call("mirror", mirror));
        expect(result(await bridge.call("subscribe", { after: 0 }))).toMatchObject({ replayed: 1 });
        const replay = bridge.frames.filter((frame) => frame.method === "deliver").map((frame) => frame.params as Delivery);
        expect(replay.map((d) => [d.endpoint, d.message.id])).toEqual([["desk/lead", plain.id]]);
        expect(drops).toEqual([{ endpoint: address, detail: { deliveries: 2, reason: "reclaim" } }]);
        expect(await mailDrops(sender)).toEqual(drops);
      } finally {
        await world.close();
      }
    }, 20000);

    for (const takeover of ["bridge", "direct claim"] as const) {
      test(`a replacement ${takeover} receives only ordinary mail sent after revocation`, async () => {
        const world = worldForTest();
        try {
          const owner = await world.device("m");
          const member = await world.device("n");
          const { socket: original } = await world.session(member, hello);
          const mirror = { endpoints: [agent("lead")], full: true };
          result(await original.call("mirror", mirror));
          const { client, socket: sender } = await world.session(owner, { machine: "source", human: true, tty: true });
          const address = `${world.account}/desk/lead`;
          const space = await client.spaceCreate({ slug: "work", key: "WORK", access: "private" });
          await client.spaceMember({ space: space.id, principal: address, role: "member" });
          const assign = () => client.create({ space: space.id, kind: "issue", title: "Private assignment", agent: address });
          // Directory hubs cannot resolve an unbound agent. Give the ask an existing assignment there.
          const prior = name === "ts" || name === "hosted" ? await assign() : null;
          await world.revoke(member);
          await waitForRevocation(sender);
          const drops = [{ endpoint: address, detail: { deliveries: prior ? 1 : 2, reason: "reclaim" } }];
          if (prior) {
            await expect(assign()).rejects.toMatchObject({ data: { code: "not_found" } });
            await expect(client.ask(prior.id, "Private question")).rejects.toMatchObject({ data: { code: "invalid_params" } });
          } else {
            const item = await assign();
            expect((await client.ask(item.id, "Private question")).message).toBeString();
          }
          const plain = result(await sender.call("send", { to: "desk/lead", body: "ordinary" })) as { id: string };
          expect(result(await sender.call("snapshot"))).toMatchObject({ unread: { [address]: prior ? 1 : 3 } });
          expect(await mailDrops(sender)).toEqual(prior ? drops : []);

          if (takeover === "bridge") {
            const { socket } = await world.session(owner, hello);
            expect(await mailDrops(sender)).toEqual(drops);
            result(await socket.call("mirror", mirror));
            expect(result(await socket.call("subscribe", { after: 0 }))).toMatchObject({ replayed: 1 });
            const replay = socket.frames.filter((frame) => frame.method === "deliver").map((frame) => frame.params as Delivery);
            expect(replay.map((d) => [d.endpoint, d.message.id])).toEqual([["desk/lead", plain.id]]);
          } else {
            const { socket } = await world.session(owner, claim);
            expect(result(await socket.call("whoami"))).toMatchObject({ address });
            const { messages } = result(await socket.call("inbox")) as { messages: Mail[] };
            expect(messages.map((m) => m.id)).toEqual([plain.id]);
          }
          expect(await mailDrops(sender)).toEqual(drops);
        } finally {
          await world.close();
        }
      }, 20000);
    }

    test("ask_wait withholds an item thread reply until the agent regains access", async () => {
      const world = worldForTest();
      try {
        const device = await world.device("m");
        const { socket: asker } = await world.session(device, claim);
        const { socket: peer } = await world.session(device, { machine: "other", claim: { handle: "peer" } });
        const { client } = await world.session(device, { machine: "source", human: true, tty: true });
        const { space, address, item } = await assignAndAsk(world, client);
        const thread = `obj:${item.id}`;
        const request = result(await asker.call("ask", { to: "other/peer", thread, body: "Ready?", wait_s: 0 })) as { id: string };
        const reply = result(await peer.call("send", { to: "desk/lead", kind: "reply", reply_to: request.id, body: "Ready" })) as { id: string };
        const wait = () => asker.call("ask_wait", { id: request.id, wait_s: 0 }).then(result);
        await client.spaceMember({ space: space.id, principal: address, remove: true });
        expect(await wait()).toEqual({ id: request.id, pending: true });
        expect(result(await peer.call("receipts", { id: reply.id }))).toMatchObject({ recipients: [{ read_at: null }] });
        await client.spaceMember({ space: space.id, principal: address, role: "member" });
        expect(await wait()).toMatchObject({ id: request.id, reply: { id: reply.id, thread } });
      } finally {
        await world.close();
      }
    }, 20000);

    // Only the TypeScript and hosted fixtures expose account membership changes.
    if (name === "ts" || name === "hosted") {
      test("ending membership drops private objectives mail even if the member rejoins", async () => {
        const world = worldForTest();
        try {
          const owner = await world.device("m");
          const member = await world.device("n");
          const { socket: bridge } = await world.session(member, hello);
          result(await bridge.call("mirror", { endpoints: [agent("lead")], full: true }));
          const { client, socket: sender } = await world.session(owner, { machine: "source", human: true, tty: true });
          const { item, address } = await assignAndAsk(world, client);
          const plain = result(await sender.call("send", { to: "desk/lead", body: "ordinary" })) as { id: string };
          expect(result(await sender.call("snapshot"))).toMatchObject({ unread: { [address]: 3 } });
          await world.membership(member, null);
          await client.get(item.id);
          const drops = await mailDrops(sender);
          await world.membership(member, "member");
          await client.get(item.id);
          expect(result(await bridge.call("subscribe", { after: 0 }))).toMatchObject({ replayed: 1 });
          const replay = bridge.frames.filter((frame) => frame.method === "deliver").map((frame) => (frame.params as Delivery).message.id);
          expect(replay).toEqual([plain.id]);
          expect(drops).toEqual([{ endpoint: address, detail: { deliveries: 2, reason: "member_ended" } }]);
          expect(await mailDrops(sender)).toEqual(drops);
        } finally {
          await world.close();
        }
      }, 20000);
    }

    test("a removed agent gets neither private mail nor summaries until access returns", async () => {
      const world = worldForTest();
      try {
        const { socket, deliveries, messages, subscribe, owner, space, address, drops } = await adoption(world, "hello", "removed");
        expect(drops).toEqual([]);
        expect(deliveries()).toEqual([]);
        const inbox = result(await socket.call("obj_forward", { from: "lead", method: "obj_inbox", params: {} }));
        expect(inbox).toMatchObject({ notifications: [], unread: 0 });
        await owner.spaceMember({ space: space.id, principal: address, role: "member" });
        await subscribe();
        expect(deliveries().map((d) => d.message.id)).toEqual(messages.map((message) => message.id));
      } finally {
        await world.close();
      }
    }, 20000);
  });
}
