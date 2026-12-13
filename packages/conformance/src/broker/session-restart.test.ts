import { Database } from "bun:sqlite";
import { expect } from "bun:test";
import { join } from "node:path";
import { waitFor } from "../targets";
import { type BrokerFixture, brokerSuite, type Start, test } from "./suite";
import { type BrokerWire, refusal, type View } from "./wire";

const key = `pid:${process.pid}:fixture`;
const childKey = `pid:${process.ppid}:child`;
const session = { process: key, session: key, harness_session: "one" };
const instance = "surface";
const wake = "claude-inbox";
const tool = "local/tool";
const coordinator = "local/coordinator";

type Stored = { session: string | null; hook_seen: number | null; connections: number; wakers: number; token_hash: string | null };
type Sent = { id: string; deliveries: { address: string; endpoint: string; seq: number }[] };
type Page = { messages: { id: string; seq: number; body: { text: string } }[]; hold: string | null };

function database<T>(broker: BrokerFixture, query: (db: Database) => T): T {
  if (broker.target.running) throw new Error("stop the broker before opening relay.db");
  const db = new Database(join(broker.target.dir, "relay.db"), { readwrite: true });
  try {
    return query(db);
  } finally {
    db.close();
  }
}

function stored(broker: BrokerFixture, id: string) {
  return database(
    broker,
    (db) => db.query<Stored, [string]>("SELECT session, hook_seen, connections, wakers, token_hash FROM endpoints WHERE id = ?").get(id)!,
  );
}

async function agents(reader: BrokerWire) {
  const { endpoints } = await reader.request<{ endpoints: View[] }>("list", { all: true });
  return endpoints.filter((e) => e.kind === "agent");
}

async function owningHook(broker: BrokerFixture, handle: string, harness_session = session.harness_session) {
  const hook = await broker.hook({ handle, ...session, harness_session });
  await hook.close();
  return hook.hello.endpoint!;
}

async function resume(broker: BrokerFixture, token: string, fields: Record<string, unknown> = {}) {
  const wire = await broker.wire();
  const hello = await wire.hello({ resume: token, ...fields });
  expect(hello.token).toBeUndefined();
  await wire.request("wake", { via: wake });
  return { wire, endpoint: hello.endpoint! };
}

async function connections(human: BrokerWire, id: string) {
  const { agents } = await human.request<{ agents: { id: string; connections: number }[] }>("agents");
  return agents.find((agent) => agent.id === id)?.connections;
}

async function disconnect(human: BrokerWire, wire: BrokerWire, id: string) {
  await wire.close();
  await waitFor(async () => (await connections(human, id)) === 0, "last session disconnect");
}

async function warmIdle(start: Start, child = false) {
  const broker = await start();
  const a = await broker.agent("tool", "claude-code", { instance }, session);
  const token = a.hello.token!;
  expect(token).toBeString();
  if (child) {
    const worker = await broker.agent("worker", "codex", {}, { process: childKey, session: childKey, lineage: [childKey, key] });
    expect(worker.hello.endpoint?.parent).toBe(tool);
  }
  await a.request("wake", { via: wake });
  const hook = await broker.hook({ handle: "tool", ...session });
  expect(hook.hello.endpoint).toMatchObject({ id: a.id, address: tool, wake });
  await hook.request("event", { kind: "stop", session_id: session.harness_session });
  await hook.close();
  await disconnect(await broker.human(), a, a.id);
  await broker.target.stop();
  const initial = stored(broker, a.id);
  expect(initial.session).toBe(key);
  const hash = initial.token_hash!;
  expect(hash).toBeString();
  const seen = Date.now() - 1_801_000;
  database(broker, (db) => db.query("UPDATE endpoints SET hook_seen = ? WHERE id = ?").run(seen, a.id));
  await broker.closeWires();
  await broker.target.start();
  const { wire, endpoint } = await resume(broker, token, { instance, harness_session: session.harness_session });
  expect(endpoint).toMatchObject({ id: a.id, address: tool });
  const human = await broker.human();
  expect(await connections(human, a.id)).toBe(1);
  expect(await wire.request("whoami")).toMatchObject({ presence: "online", wake });
  return { broker, id: a.id, token, hash, seen, wire, human };
}

async function restartAttached(start: Start) {
  const { broker, id, token, seen } = await warmIdle(start);
  await broker.target.stop();
  expect(stored(broker, id)).toMatchObject({ session: key, hook_seen: seen, connections: 1, wakers: 1 });
  await broker.closeWires();
  await broker.target.start();
  return { broker, id, token };
}

async function idleDisconnect(start: Start, child = false) {
  const { human, wire, ...idle } = await warmIdle(start, child);
  await disconnect(human, wire, idle.id);
  return idle;
}

async function stopIdle({ broker, id, hash, seen }: Awaited<ReturnType<typeof idleDisconnect>>) {
  await broker.target.stop();
  expect(stored(broker, id)).toMatchObject({ session: null, token_hash: hash, hook_seen: seen, connections: 0, wakers: 0 });
  await broker.closeWires();
}

async function restartIdle(start: Start) {
  const idle = await idleDisconnect(start);
  await stopIdle(idle);
  await idle.broker.target.start();
  return idle;
}

const offer = (wire: BrokerWire) => wire.request<Page>("inbox", { offer: true, wait_s: 3 });

async function delivery(wire: BrokerWire, human: BrokerWire, address: string, waiting = offer(wire)) {
  const body = crypto.randomUUID();
  const sent = await human.request<Sent>("send", { to: address, body });
  const { messages, hold } = await waiting;
  const seq = sent.deliveries[0]!.seq;
  expect(messages).toMatchObject([{ id: sent.id, seq, body: { text: body } }]);
  expect(hold).toBeString();
  expect(await wire.request("injected", { seqs: [seq], hold })).toEqual({ injected: 1 });
  expect(await wire.request("inbox", { offer: true })).toMatchObject({ messages: [], hold: null });
  expect(await wire.request("inbox")).toMatchObject({ messages: [{ id: sent.id, seq }] });
  expect(await wire.request("ack", { seqs: [seq] })).toEqual({ acked: 1 });
  expect(await wire.request("inbox")).toMatchObject({ messages: [] });
}

async function checkRestart(broker: BrokerFixture, id: string, token: string, legacy: boolean) {
  const human = await broker.human();
  expect(await connections(human, id)).toBe(0);
  const { wire, endpoint } = await resume(broker, token, legacy ? {} : { ...session, instance });
  expect(endpoint).toMatchObject({ id, address: tool });
  const expected = { id, address: tool, wake };
  expect(await owningHook(broker, "tool")).toMatchObject(expected);
  expect(await wire.request("whoami")).toMatchObject(expected);
  expect(await agents(human)).toEqual([expect.objectContaining({ ...expected, presence: "online" })]);
  await delivery(wire, human, tool);
  await broker.target.stop();
  expect(stored(broker, id)).toMatchObject({ session: key, connections: 1, wakers: 1 });
}

async function seedSplit(start: Start, variant: "resume" | "held" | "child" | "conflict" | "third") {
  const idle = await idleDisconnect(start, variant === "child");
  const { broker, id } = idle;
  const hook = await broker.hook({ handle: "coordinator", session: key }, { join: { handle: "coordinator" } });
  const survivor = hook.hello.endpoint!.id;
  expect(survivor).not.toBe(id);
  expect(hook.hello.token).toBeUndefined();
  await hook.request("event", { kind: "stop", session_id: session.harness_session });
  await hook.close();
  if (variant === "third") {
    const third = await broker.hook({ handle: "third", process: childKey, session: childKey });
    expect(third.hello.endpoint?.address).toBe("local/third");
    await third.close();
  }
  await stopIdle(idle);
  database(broker, (db) => {
    db.query("UPDATE endpoints SET process = ? WHERE id = ?").run(key, survivor);
    // Keep the pair ineligible until the tool socket has resumed.
    if (variant !== "resume") db.query("UPDATE endpoints SET hibernate = 'fixture', hibernated_at = ? WHERE id = ?").run(Date.now(), survivor);
    if (variant === "conflict") db.query("UPDATE endpoints SET harness_session = 'two' WHERE id = ?").run(survivor);
    if (variant === "third") db.query("UPDATE endpoints SET process = ? WHERE handle = 'third'").run(key);
  });
  await broker.target.start();
  return { ...idle, survivor };
}

async function heldSplit(start: Start, variant: "held" | "child" | "conflict" | "third" = "held") {
  const split = await seedSplit(start, variant);
  const { broker, id, token, survivor } = split;
  const { wire, endpoint } = await resume(broker, token, { ...session, instance });
  expect(endpoint).toMatchObject({ id, address: tool });
  const human = await broker.human();
  await human.request("hibernate", { endpoint: coordinator, wake: "none" });
  const listed = await agents(human);
  expect(listed.find((e) => e.id === id)).toMatchObject({ address: tool, wake });
  expect(listed.find((e) => e.id === survivor)).toMatchObject({ address: coordinator, wake: null });
  return { ...split, wire, human };
}

async function forwarded(wire: BrokerWire, human: BrokerWire, to: string) {
  const body = crypto.randomUUID();
  const sent = await human.request<Sent>("send", { to, body });
  expect(sent.deliveries).toMatchObject([{ address: coordinator, wake }]);
  const { messages } = await wire.request<Page>("inbox");
  expect(messages.at(-1)).toMatchObject({ id: sent.id, seq: sent.deliveries[0]!.seq, body: { text: body } });
}

type Diagnostic = { address: string; wake_note?: string; wake_on?: string };

async function discovery(reader: BrokerWire) {
  const { endpoints } = await reader.request<{ endpoints: View[] }>("list", { all: true });
  const { peers } = await reader.request<{ peers: Diagnostic[] }>("peers", { all: true });
  return [endpoints, peers] as const;
}

brokerSuite("broker session restart", (start) => {
  test("startup preserves the session and clears connection and waker counts before resume", async () => {
    const { broker, id } = await restartAttached(start);
    await broker.target.stop();
    expect(stored(broker, id)).toMatchObject({ session: key, connections: 0, wakers: 0 });
  });

  for (const legacy of [false, true]) {
    test(`a session keeps its endpoint and its waker across a broker restart${legacy ? " (legacy resume)" : ""}`, async () => {
      const { broker, id, token } = await restartAttached(start);
      await checkRestart(broker, id, token, legacy);
    });
  }

  test("legacy resume restores the idle session key before any hook can claim it", async () => {
    const { broker, id, token } = await restartIdle(start);
    await resume(broker, token);
    await broker.target.stop();
    expect(stored(broker, id).session).toBe(key);
  });

  test("legacy resume preserves the endpoint, owning hook, waker and delivery after an idle last disconnect", async () => {
    const { broker, id, token } = await restartIdle(start);
    await checkRestart(broker, id, token, true);
  });

  test("a split session heals at its next call", async () => {
    const { broker, id, token, hash, survivor, wire, human } = await heldSplit(start, "child");
    const first = await human.request<Sent>("send", { to: tool, body: "first" });
    const second = await human.request<Sent>("send", { to: coordinator, body: "second" });
    const third = await human.request<Sent>("send", { to: ["tool", "coordinator"], body: "third" });
    expect(third.deliveries.map((d) => d.endpoint).sort()).toEqual([id, survivor].sort());

    const expected = { id: survivor, address: coordinator, wake };
    const hooks = await Promise.all([owningHook(broker, "coordinator"), owningHook(broker, "coordinator")]);
    expect(hooks).toMatchObject([expected, expected]);
    const listed = await agents(human);
    expect(listed.filter((e) => e.id === id || e.id === survivor)).toEqual([expect.objectContaining(expected)]);
    expect(listed.find((e) => e.address === "local/worker")).toMatchObject({ parent: coordinator });
    const shell = await broker.observer({ self: [key], lineage: [key] });
    expect(shell.hello.endpoint).toMatchObject(expected);
    expect(await wire.request("whoami")).toMatchObject(expected);
    const { messages } = await wire.request<Page>("inbox");
    expect(messages.map((m) => [m.id, m.seq, m.body.text])).toEqual([
      [first.id, first.deliveries[0]!.seq, "first"],
      [second.id, second.deliveries[0]!.seq, "second"],
      [third.id, third.deliveries.find((d) => d.endpoint === survivor)!.seq, "third"],
    ]);
    await forwarded(wire, human, tool);
    await broker.target.stop();
    expect(stored(broker, id)).toMatchObject({ token_hash: null, connections: 0, wakers: 0 });
    expect(stored(broker, survivor)).toMatchObject({ token_hash: hash, session: key, connections: 1, wakers: 1 });
    const merges = database(broker, (db) =>
      db.query<{ endpoint: string; ref: string | null; detail: string }, []>("SELECT endpoint, ref, detail FROM audit WHERE event = 'merge'").all(),
    );
    expect(merges.map((m) => ({ ...m, detail: JSON.parse(m.detail) }))).toEqual([
      { endpoint: survivor, ref: null, detail: { from: tool, to: coordinator, reason: "session" } },
    ]);
    await broker.closeWires();
    await broker.target.start();
    const again = await resume(broker, token);
    expect(again.endpoint).toMatchObject({ id: survivor, address: coordinator });
    expect(await again.wire.request("whoami")).toMatchObject(expected);
    await forwarded(again.wire, await broker.human(), "tool");
  });

  for (const legacy of [false, true]) {
    test(`resume heals before the next hook${legacy ? " (legacy resume)" : ""}`, async () => {
      const { broker, token, survivor } = await seedSplit(start, "resume");
      const { wire, endpoint } = await resume(broker, token, legacy ? {} : { ...session, instance });
      expect(endpoint).toMatchObject({ id: survivor, address: coordinator });
      expect(await wire.request("whoami")).toMatchObject({ id: survivor, address: coordinator, wake });
      await broker.target.stop();
      expect(stored(broker, survivor)).toMatchObject({ connections: 1, wakers: 1 });
    });
  }

  test("an exact claim of the old name requires the survivor's lineage", async () => {
    const { broker, token, survivor, hash } = await seedSplit(start, "resume");
    const { wire } = await resume(broker, token);
    await wire.request("rename", { handle: "lead" });
    const claim = (lineage: string[]) => broker.agent("tool", "cli", { self: lineage, brief: true }, { exact: true, lineage });
    expect(await refusal(claim([childKey]))).toBe("unauthorized");
    const shell = await claim([childKey, key]);
    expect(shell.hello.endpoint).toMatchObject({ id: survivor, address: "local/lead" });
    expect(shell.hello.token).toBeUndefined();
    expect(await shell.request("whoami")).toMatchObject({ id: survivor, address: "local/lead" });
    await broker.agent("worker", "codex", {}, { process: childKey, session: childKey, lineage: [childKey, key] });
    expect(await refusal(claim([childKey, key]))).toBe("unauthorized");
    await broker.target.stop();
    expect(stored(broker, survivor)).toMatchObject({ token_hash: hash, connections: 1 });
  });

  test("an outstanding offer follows the merge", async () => {
    const { broker, wire, human } = await heldSplit(start);
    const waiting = offer(wire);
    await owningHook(broker, "coordinator");
    await delivery(wire, human, coordinator, waiting);
  });

  for (const variant of ["conflict", "third"] as const) {
    test(`an ambiguous pair is left alone${variant === "third" ? " (third hook)" : ""}`, async () => {
      const { broker, id, hash, survivor, wire, human } = await heldSplit(start, variant);
      const other = variant === "conflict" ? "two" : session.harness_session;
      expect(await owningHook(broker, "coordinator", other)).toMatchObject({ id: survivor, address: coordinator, wake: null });
      expect(await wire.request("whoami")).toMatchObject({ id, address: tool, wake });
      for (const rows of await discovery(human)) {
        expect(rows.map((row) => row.address)).toContain(tool);
        expect(rows.map((row) => row.address)).toContain(coordinator);
        for (const row of rows) {
          expect(row).not.toHaveProperty("wake_note");
          expect(row).not.toHaveProperty("wake_on");
        }
      }
      const first = await human.request<Sent>("send", { to: tool, body: "for the tool" });
      const second = await human.request<Sent>("send", { to: coordinator, body: "for the hook" });
      expect((await wire.request<Page>("inbox")).messages.map((m) => m.id)).toEqual([first.id]);
      await broker.target.stop();
      expect(stored(broker, id).token_hash).toBe(hash);
      expect(stored(broker, survivor).token_hash).toBeNull();
      database(broker, (db) => {
        expect(db.query("SELECT message_id FROM deliveries WHERE endpoint = ?").all(survivor)).toEqual([{ message_id: second.id }]);
        expect(db.query("SELECT endpoint FROM audit WHERE event = 'merge'").all()).toEqual([]);
        if (db.query("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'aliases'").get()) {
          expect(db.query("SELECT handle FROM aliases").all()).toEqual([]);
        }
      });
    });
  }

  test("wake_note in list and peers respects visibility", async () => {
    const { broker, survivor, wire, human, token, hash } = await heldSplit(start);
    const standalone = await broker.hook({ handle: "solo", process: childKey, session: childKey });
    await standalone.close();
    const visible = await discovery(human);
    expect(visible[0].find((e) => e.address === coordinator)).toMatchObject({ wake: null });
    expect(visible[1].find((e) => e.address === coordinator)).toMatchObject({ reason: expect.any(String) });
    for (const rows of visible) {
      expect(rows.find((e) => e.address === coordinator)).toMatchObject({ wake_note: "split", wake_on: tool });
      const solo = rows.find((e) => e.address === "local/solo");
      expect(solo).toMatchObject({ wake_note: "no_tool_surface" });
      expect(solo).not.toHaveProperty("wake_on");
    }

    await wire.request("rules_set", { in: ["tree:children"] });
    const hidden = await discovery(await broker.human(false));
    for (const rows of hidden) {
      expect(JSON.stringify(rows)).not.toContain(tool);
      const row = rows.find((e) => e.address === coordinator);
      expect(row).toMatchObject({ wake_note: "split" });
      expect(row).not.toHaveProperty("wake_on");
    }
    await human.request("adopt", { endpoint: "coordinator", parent: "tool" });
    expect(await owningHook(broker, "coordinator")).toMatchObject({ id: survivor, address: coordinator, wake });
    const healed = await discovery(human);
    for (const rows of healed) {
      const row = rows.find((e) => e.address === coordinator);
      expect(row).toBeDefined();
      expect(row).not.toHaveProperty("wake_note");
      expect(row).not.toHaveProperty("wake_on");
    }
    const diagnostics = JSON.stringify([visible, hidden, healed]);
    for (const secret of [key, childKey, JSON.stringify(session.harness_session), token, hash]) expect(diagnostics).not.toContain(secret);
  });
});
