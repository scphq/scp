import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { agent, marker, ReviewWorld } from "./objectives/review-world";
import { result } from "./objectives/targets";
import { enabled, ProcessTarget, targetNames, waitFor } from "./targets";

const paths = ["hello", "disconnect", "first mirror after leave"] as const;
const hello = { machine: "desk", bridge: true, topics: true, objectives: true };
type Mail = { id: string; kind: string; obj?: { item: string; type: string } };
type Delivery = { seq: number; endpoint: string; message: Mail };

async function adoption(world: ReviewWorld, path: (typeof paths)[number], mode: "same" | "changed" | "unknown" | "removed") {
  const change = mode === "changed";
  const native = world.target!.name.startsWith("rust-");
  const m = await world.device("m");
  const n = await world.device("n");
  const { socket: direct } = await world.session(m, { machine: "desk", claim: { handle: "lead", harness: "cli" } });
  const { client: owner, socket: sender } = await world.session(m, { machine: "source", human: true, tty: true });
  const frames = change ? await world.dashboard(n) : [];
  const space = await owner.spaceCreate({ slug: "work", key: "WORK", access: "private" });
  const address = `${world.account}/desk/lead`;
  await owner.spaceMember({ space: space.id, principal: address, role: "member" });
  const item = await owner.create({ space: space.id, kind: "issue", title: "Private assignment", agent: address });
  const ask = await owner.ask(item.id, "Private question");
  expect(ask.message).toBeString();
  const { messages } = result(await direct.call("inbox")) as { messages: Mail[] };
  expect(messages).toMatchObject([
    { kind: "status", obj: { type: "assigned", item: item.id } },
    { id: ask.message, kind: "request", obj: { type: "asked", item: item.id } },
  ]);
  const plain = result(await sender.call("send", { to: "desk/lead", body: "after the ask" })) as { id: string };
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
      await waitFor(() => deliveries().some((d) => d.message.id === plain.id), "ordinary mail on direct disconnect");
    }
  }
  result(await socket.call("mirror", { endpoints: [agent("lead")], full: true }));
  if (path !== "disconnect") await subscribe();
  expect(deliveries().at(-1)?.message.id).toBe(plain.id);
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
  const { rows } = result(await sender.call("log")) as { rows: { event: string; endpoint: string | null; detail: unknown }[] };
  const drops = rows.filter((row) => row.event === "objectives_mail_dropped").map(({ endpoint, detail }) => ({ endpoint, detail }));
  return { socket, deliveries, messages, plain, subscribe, owner, space, address, drops };
}

for (const name of targetNames) {
  if (name === "docker") continue;
  describe(`${name} objectives adoption`, () => {
    if (!enabled(name)) {
      test.skip("requires SCP_RELAY_BIN");
      return;
    }
    const target = new ProcessTarget(name);
    const native = name.startsWith("rust-");
    const worldForTest = () => new ReviewWorld(name === "hosted" ? "hosted" : "hub", target);
    beforeAll(() => target.start({}, {}, [], { SCP_TEST_HOOKS: "1", SCP_TEST_HOST_WRITE_FAILS: marker }), 20000);
    afterAll(() => target.stop());
    for (const path of paths) {
      for (const [mode, drop, outcome] of [
        ["same", false, "delivers the assignment and ask once for the same controller"],
        ["changed", true, "withholds private mail from a different controller"],
        ["unknown", !native, native ? "replays mail for an unknown controller" : "drops mail for an unknown controller"],
      ] as const) {
        test(`${path} ${outcome}`, async () => {
          const world = worldForTest();
          try {
            const { deliveries, messages, plain, socket, subscribe, drops, address } = await adoption(world, path, mode);
            expect(drops).toEqual(drop ? [{ endpoint: address, detail: { deliveries: 2, reason: "adoption" } }] : []);
            const received = deliveries();
            const expected = [...(drop ? [] : messages), { id: plain.id, kind: "message" }];
            expect(received.map((d) => [d.endpoint, d.message.kind, d.message.id])).toEqual(expected.map((m) => ["desk/lead", m.kind, m.id]));
            expect(result(await socket.call("ack", { seqs: received.map((d) => d.seq) }))).toEqual({ acked: expected.length });
            expect(await subscribe()).toMatchObject({ replayed: 0 });
            expect(deliveries()).toHaveLength(expected.length);
          } finally {
            await world.close();
          }
        }, 20000);
      }
    }

    // Native replay does not yet recheck the agent's current space access.
    test.skipIf(native)(
      "a removed agent gets neither private mail nor summaries until access returns",
      async () => {
        const world = worldForTest();
        try {
          const { socket, deliveries, messages, plain, subscribe, owner, space, address, drops } = await adoption(world, "hello", "removed");
          expect(drops).toEqual([]);
          expect(deliveries().map((d) => d.message.id)).toEqual([plain.id]);
          const inbox = result(await socket.call("obj_forward", { from: "lead", method: "obj_inbox", params: {} }));
          expect(inbox).toMatchObject({ notifications: [], unread: 0 });
          result(await socket.call("ack", { seqs: [deliveries()[0]!.seq] }));
          await owner.spaceMember({ space: space.id, principal: address, role: "member" });
          await subscribe();
          expect(deliveries().map((d) => d.message.id)).toEqual([plain.id, ...messages.map((message) => message.id)]);
        } finally {
          await world.close();
        }
      },
      20000,
    );
  });
}
