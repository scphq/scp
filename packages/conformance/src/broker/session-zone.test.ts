import { Database } from "bun:sqlite";
import { expect } from "bun:test";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { peerPresenceText, type PeerView } from "@scp-dev/core";
import { waitFor } from "../targets";
import { type BrokerFixture, brokerSuite, type Start, test } from "./suite";
import { type BrokerWire, refusal, type View } from "./wire";

const pid = process.pid;
const instance = "surface";
const harness = "zone-session";
const wake = "claude-inbox";
const tool = "local/tool";
const hook = "local/coordinator";

function startIn(TZ: string) {
  return execFileSync("ps", ["-o", "lstart=", "-p", String(pid)], { encoding: "utf8", env: { ...process.env, TZ, LC_ALL: "C" } }).trim();
}

function observation() {
  const second = Date.parse(`${startIn("UTC0")} GMT`) / 1000;
  expect(Number.isInteger(second)).toBe(true);
  const legacy = (offset: number) => {
    const [day, date, month, year, time] = new Date((second + offset) * 1000).toUTCString().split(" ");
    return `pid:${pid}:${day!.slice(0, 3)}-${month}-${Number(date)}-${time}-${year}`;
  };
  const summer = startIn("Etc/GMT-2");
  const winter = startIn("Etc/GMT-1");
  expect(Date.parse(`${summer} GMT`) - Date.parse(`${winter} GMT`)).toBe(3_600_000);
  const a = legacy(7200);
  const b = legacy(3600);
  expect(a).toBe(`pid:${pid}:${summer.replace(/\s+/g, "-")}`);
  expect(b).toBe(`pid:${pid}:${winter.replace(/\s+/g, "-")}`);
  if (process.platform === "darwin") return { second, legacy, a, b, key: `pid:${pid}:u${second}`, wrong: [`pid:${pid}:u${second + 1}`] };
  expect(process.platform).toBe("linux");
  const boot = BigInt(`0x${readFileSync("/proc/sys/kernel/random/boot_id", "utf8").trim().replaceAll("-", "")}`);
  const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
  const ticks = BigInt(stat.slice(stat.lastIndexOf(")") + 2).split(" ")[19]!);
  const key = (id: bigint, start: bigint) => `pid:${pid}:b${id.toString(36).padStart(25, "0")}-${start.toString(36)}`;
  return { second, legacy, a, b, key: key(boot, ticks), wrong: [key(boot ^ 1n, ticks), key(boot, ticks ^ 1n)] };
}

function database<T>(broker: BrokerFixture, query: (db: Database) => T): T {
  if (broker.target.running) throw new Error("stop the broker before opening relay.db");
  const db = new Database(join(broker.target.dir, "relay.db"), { readwrite: true });
  try {
    return query(db);
  } finally {
    db.close();
  }
}

function stored(db: Database, id: string) {
  return db.query("SELECT * FROM endpoints WHERE id = ?").get(id);
}

function literal(process: string, session = process) {
  return { process, session, session_key: session };
}

function history(db: Database, survivor?: string) {
  expect(db.query("SELECT endpoint FROM audit WHERE event = 'merge'").all()).toEqual(survivor ? [{ endpoint: survivor }] : []);
  expect(db.query("SELECT handle, endpoint FROM aliases").all()).toEqual(survivor ? [{ handle: "tool", endpoint: survivor }] : []);
}

function identities(db: Database) {
  history(db);
  return {
    rows: db
      .query<{ id: string }, []>(
        `SELECT id, handle, parent_ep, process, session, session_key, process_key, harness_session, harness_transcript, surface, token_hash
         FROM endpoints WHERE kind = 'agent' ORDER BY id`,
      )
      .all(),
    audit: db.query("SELECT * FROM audit ORDER BY id").all(),
  };
}

function claim(process: string, id: string | null, key?: string) {
  return { process, session: process, ...(id && { harness_session: id }), ...(key && { process_key: key }) };
}

async function direct(broker: BrokerFixture, process: string, id: string | null, key?: string) {
  const wire = await broker.hook({ handle: "coordinator", ...claim(process, id, key) });
  await wire.close();
  return wire.hello.endpoint!;
}

async function resume(broker: BrokerFixture, token: string, fields: Record<string, unknown> = {}) {
  const wire = await broker.wire();
  const hello = await wire.hello({ resume: token, ...fields });
  expect(hello.token).toBeUndefined();
  return { wire, endpoint: hello.endpoint! };
}

async function agents(reader: BrokerWire) {
  const { endpoints } = await reader.request<{ endpoints: View[] }>("list", { all: true });
  return endpoints.filter((e) => e.kind === "agent");
}

async function discovery(reader: BrokerWire) {
  const { peers } = await reader.request<{ peers: PeerView[] }>("peers", { all: true });
  return [await agents(reader), peers] as const;
}

type Sent = { id: string; deliveries: { address: string; endpoint: string; seq: number }[] };
type Page = { messages: { id: string; seq: number; body: { text: string } }[]; hold: string | null };

async function delivery(wire: BrokerWire, human: BrokerWire, to: string | string[], id: string, address: string) {
  const waiting = wire.request<Page>("inbox", { offer: true, wait_s: 3 });
  const body = crypto.randomUUID();
  const sent = await human.request<Sent>("send", { to, body });
  const { messages, hold } = await waiting;
  expect(sent.deliveries).toMatchObject([{ endpoint: id, address, wake }]);
  const seq = sent.deliveries[0]!.seq;
  expect(messages).toMatchObject([{ id: sent.id, seq, body: { text: body } }]);
  expect(hold).toBeString();
  expect(await wire.request("injected", { seqs: [seq], hold })).toEqual({ injected: 1 });
  expect(await wire.request("inbox", { offer: true })).toMatchObject({ messages: [], hold: null });
  expect(await wire.request("inbox")).toMatchObject({ messages: [{ id: sent.id, seq }] });
  expect(await wire.request("ack", { seqs: [seq] })).toEqual({ acked: 1 });
  expect(await wire.request("inbox")).toMatchObject({ messages: [] });
}

async function prompt(broker: BrokerFixture, human: BrokerWire, processKey: string, id: string | null) {
  const body = crypto.randomUUID();
  await human.request("send", { to: tool, body });
  const wire = await broker.observer();
  expect(wire.hello.capabilities).toContain("hook");
  const origin = Date.now();
  const result = await wire.request<{ stdout?: string; commit?: string }>("hook", {
    args: ["claude"],
    payload: { hook_event_name: "UserPromptSubmit", prompt: "go on", cwd: broker.target.home, ...(id && { session_id: id }) },
    cwd: broker.target.home,
    env: { CLAUDECODE: "1", CLAUDE_PID: String(pid), SCP_NAME: "tool", SCP_TLDR_EVERY: "0", HOME: broker.target.home, SCP_DIR: broker.target.dir },
    origin,
    ends: origin + 3500,
    ppid: pid,
    procs: [{ pid, ppid: process.ppid, start: processKey.slice(`pid:${pid}:`.length), args: "bun test", comm: "bun" }],
  });
  expect(result.stdout ?? "", `prompt under ${processKey}`).toContain(body);
  expect(result.commit).toBeString();
  await wire.request("hook_commit", { commit: result.commit });
  await wire.close();
}

async function singleton(start: Start, id: string | null, hints: "both" | "neither" | "tool" | "hook") {
  const reconnect = hints === "tool" || hints === "hook";
  const { a, b, key } = observation();
  const broker = await start();
  const agent = await broker.agent("tool", "claude-code", { instance }, claim(a, id, hints === "both" || hints === "tool" ? key : undefined));
  const expected = { id: agent.id, address: tool, wake };
  let wire: BrokerWire = agent;
  if (reconnect) {
    await broker.target.stop();
    await broker.closeWires();
    await broker.target.start();
    const resumed = await resume(broker, agent.hello.token!);
    expect(resumed.endpoint.id).toBe(agent.id);
    wire = resumed.wire;
  }
  await wire.request("wake", { via: wake });
  const human = await broker.human();
  const hint = hints === "both" || hints === "hook" ? key : undefined;
  for (const spelling of [a, b]) {
    if (reconnect) expect(await direct(broker, spelling, id, hint)).toMatchObject(expected);
    await prompt(broker, human, spelling, id);
    if (!reconnect) expect(await direct(broker, spelling, id, hint)).toMatchObject(expected);
    expect(await agents(human)).toEqual([expect.objectContaining({ ...expected, presence: "online" })]);
  }
  expect(await wire.request("whoami")).toMatchObject(expected);
  await delivery(wire, human, tool, agent.id, tool);
  await broker.target.stop();
  database(broker, (db) => {
    history(db);
    expect(db.query("SELECT endpoint FROM audit WHERE event = 'take_over'").all()).toEqual([]);
    expect(stored(db, agent.id)).toMatchObject({ ...literal(a), process_key: key, connections: 1, wakers: 1, token_hash: expect.any(String) });
  });
}

type Times = { created: number; hookSeen: number | null; lastSeen: number };

function resumedRows(second = observation().second) {
  const now = Date.now();
  const active = { created: second * 1000 - 86_400_000, hookSeen: now, lastSeen: now };
  return { toolTimes: active, hookTimes: active, toolId: harness, hookId: harness, hookSurface: harness };
}

async function exitedProcess() {
  const previous = Bun.spawn(["true"]);
  expect(await previous.exited).toBe(0);
  return observation().a.replace(`pid:${pid}:`, `pid:${previous.pid}:`);
}

type Seed = {
  a?: string;
  b?: string;
  toolId?: string | null;
  hookId?: string | null;
  toolSurface?: string | null;
  hookSurface?: string | null;
  liveId?: string;
  session?: string;
  toolTimes?: Times;
  hookTimes?: Times;
  toolKey?: string;
  toolCwd?: string;
  hookCwd?: string;
  third?: string;
  hibernateHook?: boolean;
  silent?: boolean;
  hookRules?: boolean;
};

async function seedStopped(start: Start, options: Seed) {
  const obs = observation();
  const { a = obs.a, b = obs.b, toolId = harness, hookId = harness, session = a } = options;
  const { toolSurface = toolId, hookSurface = null } = options;
  const broker = await start();
  const agent = await broker.agent("tool", "claude-code", { instance }, { ...claim(`pid:${pid}:fixture`, harness), cwd: options.toolCwd });
  const token = agent.hello.token!;
  expect(token).toBeString();
  const owner = await broker.hook({ handle: "coordinator", ...claim(`pid:${process.ppid}:other`, harness), cwd: options.hookCwd });
  const survivor = owner.hello.endpoint!.id;
  expect(survivor).not.toBe(agent.id);
  expect(owner.hello.token).toBeUndefined();
  await owner.request("event", { kind: "stop", session_id: harness });
  const third = options.third && (await broker.hook({ handle: "third", ...claim(`pid:${pid}:third`, null) })).hello.endpoint!.id;
  await broker.closeWires();
  await broker.target.stop();
  database(broker, (db) => {
    const now = Date.now();
    const recent = { created: now, lastSeen: now, hookSeen: now };
    const { toolTimes = recent, hookTimes = recent } = options;
    const update = db.query(`UPDATE endpoints SET process = ?, session = ?, session_key = ?, harness_session = ?, surface = ?,
      created_at = ?, last_seen = ?, hook_seen = ? WHERE id = ?`);
    update.run(a, a === b ? null : session, session, toolId, toolSurface, toolTimes.created, toolTimes.lastSeen, toolTimes.hookSeen, agent.id);
    update.run(b, b, b, hookId, hookSurface, hookTimes.created, hookTimes.lastSeen, hookTimes.hookSeen, survivor);
    if (third && options.third) update.run(options.third, options.third, options.third, harness, null, toolTimes.created - 1, now, now, third);
    if (options.hookRules) db.query("UPDATE endpoints SET rules = ? WHERE id = ?").run(JSON.stringify({ in: ["*"] }), survivor);
    const columns = db.query<{ name: string }, []>("PRAGMA table_info(endpoints)").all();
    if (columns.some((column) => column.name === "process_key")) {
      db.query("UPDATE endpoints SET process_key = CASE WHEN id = ? THEN ? END").run(agent.id, options.toolKey ?? null);
    }
    if (options.hibernateHook) db.query("UPDATE endpoints SET hibernate = 'fixture', hibernated_at = ? WHERE id = ?").run(now, survivor);
    expect(stored(db, agent.id)).toMatchObject({ process: a, session_key: session, token_hash: expect.any(String), harness_session: toolId });
    expect(stored(db, survivor)).toMatchObject({ ...literal(b), token_hash: null, connections: 0, wakers: 0, harness_session: hookId });
  });
  return { broker, id: agent.id, token, survivor, a, b, session, key: obs.key, third };
}

async function seed(start: Start, options: Seed = {}) {
  const pair = await seedStopped(start, options);
  await pair.broker.target.start();
  return pair;
}

async function held(start: Start, options: Seed = {}) {
  const pair = await seed(start, { ...options, hibernateHook: true });
  const { broker, id, survivor, token } = pair;
  const { wire, endpoint } = await resume(broker, token, { instance, harness_session: options.liveId ?? options.toolId ?? undefined });
  expect(endpoint).toMatchObject({ id, address: tool });
  if (!options.silent) await wire.request("wake", { via: wake });
  const human = await broker.human();
  await human.request("hibernate", { endpoint: hook, wake: "none" });
  const rows = await agents(human);
  expect(rows.find((e) => e.id === id)).toMatchObject({ address: tool, wake: options.silent ? null : wake });
  expect(rows.find((e) => e.id === survivor)).toMatchObject({ address: hook, wake: null });
  return { ...pair, wire, human };
}

type Pair = Awaited<ReturnType<typeof seed>>;

async function merged(pair: Pair, wire: BrokerWire, token: string) {
  const { broker, id, survivor, b, key } = pair;
  const expected = { id: survivor, address: hook, wake };
  for (let pass = 0; pass < 2; pass++) {
    if (pass) {
      await broker.closeWires();
      await broker.target.start();
      const again = await resume(broker, token);
      expect(again.endpoint).toMatchObject({ id: survivor, address: hook });
      wire = again.wire;
      await wire.request("wake", { via: wake });
    }
    expect(await wire.request("whoami")).toMatchObject(expected);
    expect(await direct(broker, b, harness)).toMatchObject(expected);
    const human = await broker.human();
    expect(await agents(human)).toEqual([expect.objectContaining(expected)]);
    for (const to of [tool, hook, [tool, hook]]) await delivery(wire, human, to, survivor, hook);
    await broker.target.stop();
    database(broker, (db) => {
      history(db, survivor);
      expect(stored(db, id)).toMatchObject({ token_hash: null, process_key: null, connections: 0, wakers: 0 });
      expect(stored(db, survivor)).toMatchObject({ ...literal(b), process_key: key, connections: 1, wakers: 1 });
    });
  }
}

async function raceHooks(start: Start, options: Seed = {}) {
  const pair = await held(start, options);
  const { broker, human, wire, id, token, survivor, b } = pair;
  for (const rows of await discovery(human)) expect(rows.find((e) => e.address === hook)).toMatchObject({ wake_note: "split", wake_on: tool });
  const queued = [];
  for (const to of [tool, hook, [tool, hook]]) {
    const body = crypto.randomUUID();
    const sent = await human.request<Sent>("send", { to, body });
    expect(sent.deliveries.map((d) => d.endpoint).sort()).toEqual(to === tool ? [id] : to === hook ? [survivor] : [id, survivor].sort());
    queued.push([sent.id, sent.deliveries.find((d) => d.endpoint === (to === tool ? id : survivor))!.seq, body]);
  }
  const expected = { id: survivor, address: hook, wake };
  const hooks = await Promise.all([direct(broker, b, harness), direct(broker, b, harness)]);
  expect(hooks).toMatchObject([expected, expected]);
  const { messages } = await wire.request<Page>("inbox");
  expect(messages.map((m) => [m.id, m.seq, m.body.text])).toEqual(queued);
  expect(await wire.request("ack", { seqs: messages.map((m) => m.seq) })).toEqual({ acked: 3 });
  await merged(pair, wire, token);
}

async function fresh(start: Start, onHook: boolean, options: Seed = {}) {
  const pair = await held(start, options);
  const { broker, a, b, key, wire, token, survivor } = pair;
  const next = await broker.agent(onHook ? "coordinator" : "tool", "claude-code", { instance: "next" }, claim(onHook ? b : a, harness, key));
  expect(next.hello.endpoint).toMatchObject({ id: survivor, address: hook });
  expect(next.hello.token).toBeString();
  expect(next.hello.token).not.toBe(token);
  await waitFor(() => wire.closed, "superseded tool surface");
  expect(wire.frames.some((f) => f.method === "superseded")).toBe(true);
  expect(await refusal(resume(broker, token))).toBe("unauthorized");
  await next.request("wake", { via: wake });
  await merged(pair, next, next.hello.token!);
}

async function resumeHeals(start: Start, options: Seed, fields: Record<string, unknown> = {}) {
  const pair = await seed(start, options);
  const { wire, endpoint } = await resume(pair.broker, pair.token, fields);
  expect(endpoint).toMatchObject({ id: pair.survivor, address: hook });
  await wire.request("wake", { via: wake });
  await merged(pair, wire, pair.token);
}

async function resumeStaysSplit(start: Start, options: Seed, fields: Record<string, unknown> = {}) {
  const { broker, token, id, survivor } = await seed(start, options);
  const { endpoint } = await resume(broker, token, fields);
  expect(endpoint).toMatchObject({ id, address: tool });
  await broker.target.stop();
  database(broker, (db) => {
    history(db);
    expect(stored(db, id)).toMatchObject({ token_hash: expect.any(String) });
    expect(stored(db, survivor)).toMatchObject({ token_hash: null });
  });
}

async function noRepair(start: Start, options: Seed, caller: string | null = options.hookId ?? harness) {
  const { broker, human, wire, id, survivor, a, b, session } = await held(start, options);
  expect(await direct(broker, b, caller)).toMatchObject({ id: survivor, address: hook, wake: null });
  expect(await wire.request("whoami")).toMatchObject({ id, address: tool, wake });
  // Discovery has no caller, so a refusal based only on the call still permits a visible split.
  const callerOnly = caller !== (options.hookId ?? harness);
  if (callerOnly) await wire.request("rules_set", { in: ["tree:children"] });
  for (const rows of await discovery(callerOnly ? await broker.human(false) : human)) {
    const row = rows.find((e) => e.address === hook);
    expect(row).toBeDefined();
    expect(row).not.toHaveProperty("wake_on");
  }
  await broker.target.stop();
  database(broker, (db) => {
    history(db);
    expect(stored(db, id)).toMatchObject({ ...literal(a, session), token_hash: expect.any(String) });
    expect(stored(db, survivor)).toMatchObject({ ...literal(b), token_hash: null });
  });
}

async function heals(start: Start, options: Seed, caller: string | null = harness) {
  const { broker, wire, survivor, a, b, key } = await held(start, options);
  const expected = { id: survivor, address: hook, wake };
  expect(await direct(broker, b, caller)).toMatchObject(expected);
  expect(await wire.request("whoami")).toMatchObject(expected);
  await broker.target.stop();
  database(broker, (db) => {
    history(db, survivor);
    expect(stored(db, survivor)).toMatchObject({ ...literal(b), ...(a !== b && { process_key: key }) });
  });
}

async function noNote(reader: BrokerWire) {
  for (const rows of await discovery(reader)) {
    const row = rows.find((e) => e.address === hook);
    expect(row).toBeDefined();
    expect(row).not.toHaveProperty("wake_note");
    expect(row).not.toHaveProperty("wake_on");
  }
}

async function unattended(start: Start) {
  const { a } = observation();
  const broker = await start();
  const owner = await broker.hook({ handle: "coordinator", ...claim(a, null) });
  const id = owner.hello.endpoint!.id;
  await (await broker.human()).request("send", { to: hook, body: "check" });
  await broker.closeWires();
  await broker.target.stop();
  database(broker, (db) => {
    const old = Date.now() - 3_601_000;
    db.query("UPDATE endpoints SET created_at = ?, hook_owned = ?, hook_seen = ? WHERE id = ?").run(old, old, old, id);
  });
  await broker.target.start();
  return { broker, id, a };
}

async function draining(start: Start) {
  const { human, wire } = await held(start);
  for (let i = 0; i < 100; i++) await human.request("send", { to: tool, body: "x".repeat(16_000) });
  const stalled = wire.stall();
  const reply = wire.request<Page>("inbox");
  await stalled;
  const closing = wire.close();
  try {
    await waitFor(async () => !(await agents(human)).find((e) => e.address === hook)?.wake_note, "draining tool");
    await noNote(human);
    expect(wire.closed).toBe(false);
  } finally {
    wire.resume();
    await Promise.all([closing, reply]);
  }
}

brokerSuite("broker session zone", (start) => {
  test("a shifted singleton checks its stored id and surface before joining or accepting an owning event", async () => {
    const { a, legacy, key } = observation();
    for (const [storedId, surface] of [
      [harness, null],
      [null, harness],
      [null, null],
    ] as const) {
      const broker = await start();
      const { id } = await broker.agent("tool", "claude-code", { instance }, claim(a, null));
      await broker.closeWires();
      await broker.target.stop();
      const before = database(broker, (db) => {
        db.query("UPDATE endpoints SET session = ?, hook_seen = ?, process_key = NULL, harness_session = ?, surface = ? WHERE id = ?").run(
          a,
          Date.now(),
          storedId,
          surface,
          id,
        );
        return identities(db);
      });
      const join = (offset: number, caller: string | null) => broker.hook({ handle: "coordinator", ...claim(legacy(3600 + offset), caller), join_only: true });
      await broker.target.start();
      for (const offset of [-1, 0, 1]) {
        if (storedId || surface) expect(await refusal(join(offset, "other"))).toBe("not_found");
        if (offset !== 0) {
          expect(await refusal(join(offset, null))).toBe("not_found");
          if (!storedId && !surface) expect(await refusal(join(offset, harness))).toBe("not_found");
        }
      }
      await broker.target.stop();
      expect(database(broker, identities)).toEqual(before);
      await broker.closeWires();
      await broker.target.start();
      const silent = await join(0, null);
      expect(silent.hello.endpoint?.id).toBe(id);
      await silent.close();
      for (const offset of storedId || surface ? [-1, 0, 1] : [0]) {
        const owner = await join(offset, harness);
        expect(owner.hello.endpoint?.id).toBe(id);
        if (storedId || surface) await owner.request("event", { kind: "stop", session_id: "other" });
        await owner.close();
      }
      await broker.target.stop();
      database(broker, (db) => {
        expect(identities(db)).toEqual({ ...before, rows: before.rows.map((row) => ({ ...row, process_key: key })) });
      });
    }
  }, 60_000);

  test("a third spelling cannot join or restore a recent pair with a different caller id", async () => {
    const { legacy } = observation();
    const { broker, id, token } = await seedStopped(start, {});
    const before = database(broker, identities);
    await broker.target.start();
    for (const offset of [-1, 0, 1]) {
      const join = broker.hook({ handle: "coordinator", ...claim(legacy(offset), "other"), join_only: true });
      expect(await refusal(join)).toBe("not_found");
    }
    expect((await resume(broker, token, claim(legacy(0), "other"))).endpoint.id).toBe(id);
    await broker.target.stop();
    expect(database(broker, identities)).toEqual({ ...before, audit: [...before.audit, expect.objectContaining({ event: "resume", endpoint: id })] });
  });

  test("a shifted resume rechecks the hook surface at commit", async () => {
    const { legacy } = observation();
    const { broker, id, survivor, token } = await seedStopped(start, {});
    const before = database(broker, (db) => {
      db.exec(`CREATE TRIGGER late_surface AFTER INSERT ON audit WHEN NEW.event = 'resume' BEGIN
        UPDATE endpoints SET surface = 'other' WHERE handle = 'coordinator';
      END`);
      return identities(db);
    });
    await broker.target.start();
    expect((await resume(broker, token, claim(legacy(0), harness))).endpoint.id).toBe(id);
    await broker.target.stop();
    expect(database(broker, identities)).toEqual({
      rows: before.rows.map((row) => (row.id === survivor ? { ...row, surface: "other" } : row)),
      audit: [...before.audit, expect.objectContaining({ event: "resume", endpoint: id })],
    });
  });

  test("a third spelling needs both stored ids and may omit the caller id on a recent pair", async () => {
    const { legacy } = observation();
    const missing = await seedStopped(start, { toolId: null, toolSurface: harness });
    const before = database(missing.broker, identities);
    await missing.broker.target.start();
    for (const offset of [-1, 0, 1]) {
      const join = missing.broker.hook({ handle: "coordinator", ...claim(legacy(offset), harness), join_only: true });
      expect(await refusal(join)).toBe("not_found");
    }
    await missing.broker.target.stop();
    expect(database(missing.broker, identities)).toEqual(before);
    for (const offset of [-1, 0, 1]) {
      for (const caller of [harness, null]) {
        const { broker, survivor, b, key } = await seed(start);
        const owner = await broker.hook({ handle: "coordinator", ...claim(legacy(offset), caller), join_only: true });
        expect(owner.hello.endpoint?.id).toBe(survivor);
        await broker.target.stop();
        database(broker, (db) => {
          history(db, survivor);
          expect(stored(db, survivor)).toMatchObject({ ...literal(b), process_key: key, token_hash: expect.any(String) });
        });
      }
    }
  }, 60_000);

  test("a connecting claim on the tool without a session key skips repair", async () => {
    const { broker, id, survivor, a, b } = await held(start, { liveId: harness });
    const next = await broker.agent("tool", "claude-code", { instance: "next" }, { process: a, harness_session: harness });
    expect(next.id).toBe(id);
    await broker.target.stop();
    database(broker, (db) => {
      history(db);
      expect(stored(db, id)).toMatchObject({ process: a, token_hash: expect.any(String) });
      expect(stored(db, survivor)).toMatchObject({ ...literal(b), token_hash: null });
    });
  });

  test("a direct tool claim on the hook survives a repair veto without replacing the waker", async () => {
    const { broker, human, wire, id, survivor, a, b, token } = await held(start, { hookRules: true });
    await wire.request("rules_set", { in: ["tree:children"] });
    const next = await broker.agent("coordinator", "claude-code", { instance: "next" }, claim(b, harness));
    expect(next.id).toBe(survivor);
    expect(next.hello.token).toBeString();
    expect(next.hello.token).not.toBe(token);
    expect(await wire.request("whoami")).toMatchObject({ id, address: tool, wake });
    expect((await resume(broker, token)).endpoint.id).toBe(id);
    for (const rows of await discovery(human)) expect(rows.find((e) => e.address === hook)).toMatchObject({ wake_note: "split", wake_on: tool });
    await wire.request("rules_set", { in: ["*"] });
    expect(await direct(broker, b, harness)).toMatchObject({ id: survivor, wake: null });
    for (const rows of await discovery(human)) expect(rows.find((e) => e.address === hook)).toMatchObject({ wake_note: "split", wake_on: tool });
    await next.close();
    const restarted = await broker.agent("tool", "claude-code", { instance: "restarted" }, claim(b, harness));
    expect(restarted.hello.endpoint).toMatchObject({ id: survivor, address: hook });
    expect(await wire.request("whoami")).toMatchObject({ id, address: tool, wake });
    await broker.target.stop();
    database(broker, (db) => {
      history(db);
      expect(stored(db, id)).toMatchObject({ ...literal(a), wakers: 1 });
      expect(stored(db, survivor)).toMatchObject({ ...literal(b), token_hash: expect.any(String), wakers: 0 });
    });
  });

  for (const state of ["created", "reclaimed"]) {
    test(`verified literal contact corrects a stale process key on a row ${state} by a previous broker`, async () => {
      const { a, b, wrong, key, second } = observation();
      const created = second * 1000 - (state === "reclaimed" ? 1 : 0);
      const broker = await start();
      const agent = await broker.agent("tool", "claude-code", { instance }, claim(a, harness));
      await broker.closeWires();
      await broker.target.stop();
      database(broker, (db) => {
        db.query("UPDATE endpoints SET process_key = ?, created_at = ?, session = ?, hook_seen = ? WHERE id = ?").run(
          wrong[0]!,
          created,
          a,
          Date.now(),
          agent.id,
        );
      });
      await broker.target.start();
      expect((await direct(broker, a, harness)).id).toBe(agent.id);
      expect((await direct(broker, b, harness)).id).toBe(agent.id);
      const cleaned = await broker.hook({ handle: "coordinator", ...claim(b, harness), process: ` ${b} `, join_only: true });
      expect(cleaned.hello.endpoint?.id).toBe(agent.id);
      await cleaned.close();
      await broker.target.stop();
      database(broker, (db) => {
        history(db);
        expect(stored(db, agent.id)).toMatchObject({ ...literal(a), process_key: key, created_at: created });
      });
    });
  }

  test("a zone change between the MCP server's start and a hook does not split the session", async () => {
    for (const id of [harness, null]) {
      await singleton(start, id, "neither");
      await singleton(start, id, "both");
    }
  });

  test("a pair split by an earlier zone change heals at its next call, mail to both names arrives once and wakes", async () => {
    await raceHooks(start);
    for (const onHook of [false, true]) await fresh(start, onHook);
    const { a, key } = observation();
    await resumeHeals(start, {});
    await resumeHeals(start, {}, claim(a, harness, key));
  }, 90_000);

  test("two hooks race to heal a resumed split once, with one wake and one delivery to both names", async () => {
    await raceHooks(start, resumedRows());
  });

  test("a legacy MCP token resume heals two older rows before any hook, even without recent activity", async () => {
    await resumeHeals(start, resumedRows());
    const stale = observation().second * 1000 - 1;
    const cold = { created: stale, hookSeen: stale, lastSeen: stale };
    await resumeHeals(start, { toolTimes: cold, hookTimes: cold });
    await resumeHeals(start, { toolTimes: { ...cold, hookSeen: Date.now() } });
    await resumeHeals(start, { toolTimes: { ...cold, lastSeen: Date.now() } });
  }, 60_000);

  test("a restart leaves the resumed pair split until the first eligible call", async () => {
    const pair = await seed(start, resumedRows());
    const { broker, id, survivor, token, a, b } = pair;
    const human = await broker.human();
    const rows = await agents(human);
    expect(rows.find((e) => e.id === id)).toMatchObject({ address: tool });
    expect(rows.find((e) => e.id === survivor)).toMatchObject({ address: hook });

    // Restart clears all wakers. A contradictory hint lets the tool reconnect without repairing.
    const { wire, endpoint } = await resume(broker, token, claim(a, null, observation().wrong[0]!));
    expect(endpoint).toMatchObject({ id, address: tool });
    await wire.request("wake", { via: wake });
    for (const list of await discovery(human)) expect(list.find((e) => e.address === hook)).toMatchObject({ wake_note: "split", wake_on: tool });
    expect(await direct(broker, b, harness)).toMatchObject({ id: survivor, address: hook, wake });
    await merged(pair, wire, token);
  });

  test("a resume that changes cwd heals the split because cwd is not an identity gate", async () => {
    const { a, second } = observation();
    const rows = { ...resumedRows(second), toolCwd: "/work/first", hookCwd: "/work/second" };
    await resumeHeals(start, rows, { ...claim(a, harness), instance, cwd: "/work/third" });
  });

  test("a replacement tool on either spelling heals a resumed split and supersedes the old surface", async () => {
    for (const onHook of [false, true]) await fresh(start, onHook, resumedRows());
  });

  test("an older endpoint heals with a newer one in either role when the caller reports the session id", async () => {
    const { toolTimes, hookTimes } = resumedRows();
    await heals(start, { toolTimes });
    await heals(start, { hookTimes });
  });

  test("a hook without a session id leaves a resumed split visible until a hook reports the id", async () => {
    const pair = await held(start, resumedRows());
    const { broker, wire, human, id, survivor, b, token } = pair;
    expect(await direct(broker, b, null)).toMatchObject({ id: survivor, address: hook, wake: null });
    expect(await wire.request("whoami")).toMatchObject({ id, address: tool, wake });
    for (const rows of await discovery(human)) expect(rows.find((e) => e.address === hook)).toMatchObject({ wake_note: "split", wake_on: tool });
    expect(await direct(broker, b, harness)).toMatchObject({ id: survivor, address: hook, wake });
    await merged(pair, wire, token);
  });

  test("an owning event can report the session id missing from the hook's hello", async () => {
    const pair = await held(start, resumedRows());
    const owner = await pair.broker.hook({ handle: "coordinator", ...claim(pair.b, null) });
    expect(owner.hello.endpoint).toMatchObject({ id: pair.survivor, wake: null });
    await owner.request("event", { kind: "stop", session_id: harness });
    await owner.close();
    await merged(pair, pair.wire, pair.token);
  });

  test("an owning event cannot repair a split by supplying a missing session id itself", async () => {
    const { broker, wire, id, survivor, b } = await held(start, { ...resumedRows(), hookId: null, hookSurface: null });
    const owner = await broker.hook({ handle: "coordinator", ...claim(b, null) });
    expect(owner.hello.endpoint).toMatchObject({ id: survivor, wake: null });
    await owner.request("event", { kind: "stop", session_id: harness });
    expect(await wire.request("whoami")).toMatchObject({ id, address: tool, wake });
    await broker.target.stop();
    database(broker, (db) => {
      history(db);
      expect(stored(db, survivor)).toMatchObject({ harness_session: harness, process_key: null, token_hash: null });
    });
  });

  for (const age of ["before", "at"]) {
    test(`a literal hook cannot replace a conflicting session for a later repair when created ${age} process start`, async () => {
      const { second } = observation();
      const hookTimes = { ...resumedRows(second).hookTimes, created: second * 1000 - (age === "before" ? 1 : 0) };
      const { broker, survivor, b, token, id } = await seedStopped(start, { hookTimes, hookId: "other" });
      const before = database(broker, (db) => {
        db.query("UPDATE endpoints SET harness_transcript = '/work/other.jsonl' WHERE id = ?").run(survivor);
        return identities(db).rows;
      });
      await broker.target.start();
      const { wire } = await resume(broker, token, { instance, harness_session: harness });
      const owner = await broker.hook({ handle: "coordinator", ...claim(b, null) });
      expect(owner.hello.endpoint).toMatchObject({ id: survivor, wake: null });
      await owner.request("event", { kind: "stop", session_id: harness, transcript_path: `/work/${harness}.jsonl` });
      expect(await wire.request("whoami")).toMatchObject({ id, address: tool });
      await broker.target.stop();
      expect(database(broker, identities).rows).toEqual(before);
      await broker.closeWires();
      await broker.target.start();
      expect(await direct(broker, b, harness)).toMatchObject({ id: survivor, address: hook, wake: null });
      await broker.target.stop();
      expect(database(broker, identities).rows).toEqual(before);
    });
  }

  for (const secondHook of [false, true]) {
    test(`a literal startup cannot give a shifted MCP the old hook's name ${secondHook ? "after another hook" : "immediately"}`, async () => {
      const { a, b, second } = observation();
      const broker = await start();
      const old = await broker.hook({ handle: "coordinator", ...claim(b, "other") });
      const id = old.hello.endpoint!.id;
      await old.request("event", { kind: "stop", session_id: "other", transcript_path: "/work/other.jsonl" });
      await broker.closeWires();
      await broker.target.stop();
      database(broker, (db) => {
        db.query("UPDATE endpoints SET created_at = ?, process_key = NULL WHERE id = ?").run(second * 1000 - 1, id);
      });
      await broker.target.start();
      const owner = await broker.hook({ handle: "coordinator", ...claim(b, harness) });
      expect(owner.hello.endpoint!.id).toBe(id);
      await owner.request("event", { kind: "session_start", summary: "startup", session_id: harness, transcript_path: `/work/${harness}.jsonl` });
      await owner.close();
      if (secondHook) {
        const next = await broker.hook({ handle: "coordinator", ...claim(b, harness) });
        expect(next.hello.endpoint!.id).toBe(id);
        await next.request("event", { kind: "tool", session_id: harness });
        await next.close();
      }
      const agent = await broker.agent("tool", "claude-code", { instance }, claim(a, harness));
      expect(agent.id).not.toBe(id);
      await broker.target.stop();
      database(broker, (db) => {
        history(db);
        expect(stored(db, id)).toMatchObject({ ...literal(b), harness_session: "other", harness_transcript: "/work/other.jsonl", token_hash: null });
        expect(stored(db, agent.id)).toMatchObject({ ...literal(a), surface: harness, token_hash: expect.any(String) });
      });
    });
  }

  test("a missed clear keeps a live MCP's session and token until a sourced start", async () => {
    const { b } = observation();
    const broker = await start();
    const agent = await broker.agent("coordinator", "claude-code", { instance }, claim(b, "other"));
    const old = await broker.hook({ handle: "coordinator", ...claim(b, "other") });
    await old.request("event", { kind: "stop", session_id: "other", transcript_path: "/work/other.jsonl" });
    const owner = await broker.hook({ handle: "coordinator", ...claim(b, harness) });
    expect(owner.hello.endpoint!.id).toBe(agent.id);
    await owner.request("event", { kind: "tool", summary: "clear", session_id: harness, transcript_path: `/work/${harness}.jsonl` });
    await owner.request("event", { kind: "stop", session_id: harness });
    await broker.target.stop();
    database(broker, (db) => {
      history(db);
      expect(stored(db, agent.id)).toMatchObject({ connections: 1, harness_session: "other", harness_transcript: "/work/other.jsonl" });
    });
    await broker.closeWires();
    await broker.target.start();
    expect((await resume(broker, agent.hello.token!, { instance, harness_session: "other" })).endpoint.id).toBe(agent.id);
    const next = await broker.hook({ handle: "coordinator", ...claim(b, harness) });
    await next.request("event", { kind: "session_start", summary: "clear", session_id: harness, transcript_path: `/work/${harness}.jsonl` });
    await broker.target.stop();
    database(broker, (db) => {
      history(db);
      expect(stored(db, agent.id)).toMatchObject({ connections: 1, harness_session: harness, harness_transcript: `/work/${harness}.jsonl` });
    });
  });

  for (const summary of ["clear", "resume", "compact"]) {
    test(`a literal ${summary} updates the split hook for discovery and resume by id`, async () => {
      const { broker, human, wire, id, survivor, b } = await held(start, { hookId: "other" });
      const owner = await broker.hook({ handle: "coordinator", ...claim(b, harness) });
      expect(owner.hello.endpoint!.id).toBe(survivor);
      await owner.request("event", { kind: "session_start", summary, session_id: harness, transcript_path: `/work/${harness}.jsonl` });
      expect(await wire.request("whoami")).toMatchObject({ id, address: tool, wake });
      for (const rows of await discovery(human)) expect(rows.find((e) => e.address === hook)).toMatchObject({ wake_note: "split", wake_on: tool });
      await owner.request("event", { kind: "session_end" });
      await owner.close();
      const next = await broker.hook({ handle: "fresh", ...claim(`pid:${process.ppid}:next`, harness) });
      expect(next.hello.endpoint).toMatchObject({ id: survivor, address: hook });
      await broker.target.stop();
      database(broker, (db) => {
        history(db);
        expect(stored(db, survivor)).toMatchObject({ harness_session: harness, harness_transcript: `/work/${harness}.jsonl`, token_hash: null });
      });
    });
  }

  test("an OpenCode plugin can switch sessions on ordinary events", async () => {
    const broker = await start();
    const owner = await broker.hook({ handle: "coordinator", harness: "opencode", ...claim(observation().b, null) });
    await owner.request("event", { kind: "session_start", summary: "startup", session_id: "first" });
    await owner.request("event", { kind: "stop", session_id: "second" });
    await broker.target.stop();
    expect(database(broker, (db) => stored(db, owner.hello.endpoint!.id))).toMatchObject({ harness_session: "second" });
  });

  test("joining a resumed split by a third spelling requires the session id", async () => {
    const pair = await held(start, resumedRows());
    const third = observation().legacy(0);
    const joinOnly = (id: string | null) => pair.broker.hook({ handle: "coordinator", ...claim(third, id), join_only: true });
    expect(await refusal(joinOnly(null))).toBe("not_found");
    const owner = await joinOnly(harness);
    expect(owner.hello.endpoint).toMatchObject({ id: pair.survivor, address: hook, wake });
    await owner.close();
    await merged(pair, pair.wire, pair.token);
  });

  test("both older rows must already store the same session id and agree with the surfaces", async () => {
    const rows = resumedRows();
    for (const variant of [
      { toolId: "other" },
      { toolId: null, toolSurface: harness },
      { hookId: null },
      { toolId: null, hookId: null, hookSurface: null },
      { toolSurface: "other" },
      { hookSurface: "other" },
      { liveId: "other" },
    ]) {
      await noRepair(start, { ...rows, ...variant });
    }
    await noRepair(start, rows, "other");
  }, 60_000);

  test("a tool left on a dead pid stays separate even with the same session id", async () => {
    await noRepair(start, { ...resumedRows(), a: await exitedProcess() });
  });

  test("repairing the live pair leaves the same session's earlier dead pid and handle alone", async () => {
    const dead = await exitedProcess();
    const { broker, b, wire, survivor, third, key } = await held(start, { ...resumedRows(), third: dead });
    const expected = { id: survivor, address: hook, wake };
    expect(await direct(broker, b, harness)).toMatchObject(expected);
    expect(await wire.request("whoami")).toMatchObject(expected);
    await broker.target.stop();
    database(broker, (db) => {
      history(db, survivor);
      expect(stored(db, survivor)).toMatchObject({ ...literal(b), process_key: key, token_hash: expect.any(String) });
      expect(stored(db, third!)).toMatchObject({ handle: "third", process: dead, harness_session: harness, token_hash: null });
    });
  });

  test("a dead run with a plausible third spelling on the same pid keeps all three handles separate", async () => {
    const { broker, b, survivor, third, id, token } = await seedStopped(start, { ...resumedRows(), third: observation().legacy(0) });
    const before = database(broker, (db) => {
      db.query("UPDATE endpoints SET session = NULL, hook_seen = NULL, hook_ended = created_at, last_seen = created_at WHERE id = ?").run(third!);
      return identities(db).rows;
    });
    await broker.target.start();
    const { wire } = await resume(broker, token);
    expect(await direct(broker, b, harness)).toMatchObject({ id: survivor, address: hook, wake: null });
    expect(await wire.request("whoami")).toMatchObject({ id, address: tool });
    await broker.target.stop();
    expect(database(broker, identities).rows).toEqual(before);
  });

  test("the first owning hook with the session id heals even when both rows lack recent activity", async () => {
    const stale = observation().second * 1000 - 1;
    const cold = { created: stale, hookSeen: stale, lastSeen: stale };
    const { broker, id, survivor, b, key } = await seed(start, { toolTimes: cold, hookTimes: cold });
    expect(await direct(broker, b, harness)).toMatchObject({ id: survivor, address: hook });
    await broker.target.stop();
    database(broker, (db) => {
      history(db, survivor);
      expect(stored(db, id)).toMatchObject({ token_hash: null, process_key: null });
      expect(stored(db, survivor)).toMatchObject({ ...literal(b), process_key: key, token_hash: expect.any(String) });
    });
  });

  test("recent activity and an exact stored key cannot replace the caller's session id", async () => {
    const { second, key } = observation();
    const older = { ...resumedRows(second).toolTimes, created: second * 1000 - 1 };
    await noRepair(start, { toolTimes: older }, null);
    await noRepair(start, { hookTimes: older }, null);
    await noRepair(start, { toolTimes: older, toolKey: key }, null);
  });

  test("an unknown token cannot repair a resumed split", async () => {
    const { broker, id, survivor } = await seed(start, resumedRows());
    expect(await refusal(resume(broker, `kre_${"0".repeat(64)}`))).toBe("unauthorized");
    await broker.target.stop();
    database(broker, (db) => {
      history(db);
      expect(stored(db, id)).toMatchObject({ token_hash: expect.any(String) });
      expect(stored(db, survivor)).toMatchObject({ token_hash: null });
    });
  });

  test("token authentication cannot override a conflicting id, process key or hint", async () => {
    const { a, second, wrong } = observation();
    const rows = resumedRows(second);
    await resumeStaysSplit(start, rows, { harness_session: "other" });
    for (const toolKey of wrong) {
      await resumeStaysSplit(start, { ...rows, toolKey });
      await resumeStaysSplit(start, rows, claim(a, harness, toolKey));
    }
  }, 60_000);

  test("a token resume cannot repair a split without a recorded hook event on the hook endpoint", async () => {
    const rows = resumedRows();
    await resumeStaysSplit(start, { ...rows, hookTimes: { ...rows.hookTimes, hookSeen: null } });
  });

  test("a token resume heals an inactive older tool with a verified stored key", async () => {
    const { second, key } = observation();
    const stale = second * 1000 - 1;
    const toolTimes = { ...resumedRows(second).toolTimes, hookSeen: stale, lastSeen: stale };
    await resumeHeals(start, { toolTimes, toolKey: key });
  });

  test("a legacy-spelling MCP server and a new hook are one session", async () => {
    await singleton(start, harness, "hook");
    await singleton(start, harness, "tool");
  });

  test("an older singleton without a stored process key refuses a shifted join even with the session id", async () => {
    const { a, b, second } = observation();
    const broker = await start();
    const { id } = await broker.agent("tool", "claude-code", { instance }, claim(a, harness));
    await broker.closeWires();
    await broker.target.stop();
    database(broker, (db) => {
      const now = Date.now();
      db.query(`UPDATE endpoints SET process_key = NULL, session = ?, harness_session = ?, created_at = ?,
        hook_seen = ?, last_seen = ? WHERE id = ?`).run(a, harness, second * 1000 - 1, now, now, id);
    });
    await broker.target.start();
    for (const caller of [null, harness]) {
      expect(await refusal(broker.hook({ handle: "coordinator", ...claim(b, caller), join_only: true }))).toBe("not_found");
    }
    await broker.target.stop();
    database(broker, (db) => {
      history(db);
      expect(stored(db, id)).toMatchObject({ ...literal(a), process_key: null });
    });
  });

  test("same pid, different harness session id never merges", async () => {
    const { legacy } = observation();
    const pair = { a: legacy(19800), b: legacy(20700) };
    for (const variant of [{ hookId: "other" }, { toolId: null }, { hookId: null }, { liveId: "other" }, { session: "env:custom" }]) {
      await noRepair(start, { ...pair, ...variant });
    }
    await noRepair(start, pair, "other");
    await heals(start, { ...pair, b: pair.a, toolId: "other" });
    await heals(start, pair);
  });

  for (const offset of [0, -1, 1]) {
    test(`a reused pid with ${offset}s drift requires matching session ids even after a backward clock step`, async () => {
      const { second, legacy } = observation();
      const { toolTimes } = resumedRows(second);
      const afterStep = { ...toolTimes, created: second * 1000 + 3_600_000 };
      for (const times of [toolTimes, afterStep]) {
        const pair = { a: legacy(-3600 + offset), b: legacy(0), toolTimes: times };
        await noRepair(start, { ...pair, toolId: "other" });
        await heals(start, { ...pair, toolId: harness });
      }
    }, 60_000);
  }

  test("a matching session id allows an older row only with verified process spellings", async () => {
    const { second, legacy, wrong } = observation();
    const pair = { a: legacy(-3600), b: legacy(0) };
    const created = second * 1000 - 1;
    const cold = { ...pair, toolTimes: { created, hookSeen: created, lastSeen: created } };
    await resumeHeals(start, cold);
    await heals(start, cold);
    await heals(start, { ...pair, toolTimes: { ...resumedRows(second).toolTimes, created } });
    await noRepair(start, { a: legacy(-3593), b: legacy(7) });
    for (const toolKey of wrong) await noRepair(start, { ...pair, toolKey });
    const atStart = { created: second * 1000, hookSeen: Date.now(), lastSeen: Date.now() };
    await heals(start, { ...pair, toolTimes: atStart, hookTimes: atStart }, null);
  }, 60_000);

  test("the terminal sees unattended mail on the first list after restart", async () => {
    const { broker, id, a } = await unattended(start);
    const terminal = await broker.human();
    expect((await agents(terminal)).find((e) => e.id === id)?.delivery_note).toBe("unattended");
    const scoped = await agents(await broker.human(false));
    expect(scoped.find((e) => e.id === id)).not.toHaveProperty("delivery_note");
    const resumed = await broker.hook({ handle: "coordinator", ...claim(a, null) });
    expect(resumed.hello.endpoint!.id).toBe(id);
    expect((await agents(terminal)).find((e) => e.id === id)?.delivery_note).toBe("no_push");
  });

  for (const legacy of [false, true]) {
    test(`a terminal list query preserves delivery notes with ${legacy ? "legacy" : "local"} addresses`, async () => {
      const { broker, id, a } = await unattended(start);
      const terminal = await broker.wire();
      const capabilities = legacy ? ["agent_search"] : ["local_addresses", "agent_search"];
      await terminal.hello({ human: true, tty: true, capabilities });
      const address = legacy ? "me/coordinator" : hook;
      const check = async (note: string) => {
        const plain = (await agents(terminal)).find((e) => e.id === id);
        expect(plain).toMatchObject({ address, delivery_note: note });
        expect(await terminal.request("list", { all: true, query: address })).toMatchObject({
          endpoints: [{ id, address, delivery_note: plain!.delivery_note }],
          omitted: 0,
        });
      };
      await check("unattended");
      const resumed = await broker.hook({ handle: "coordinator", ...claim(a, null) });
      expect(resumed.hello.endpoint!.id).toBe(id);
      await check("no_push");
    });
  }

  test("possible split requires a unique exact pair and permission to message both", async () => {
    const { legacy, second } = observation();
    const before = { created: second * 1000 - 1, hookSeen: Date.now(), lastSeen: Date.now() };
    for (const [variant, possible] of [
      [{ toolId: null }, true],
      [{ hookId: null, hookSurface: harness }, true],
      [{ toolId: null, hookId: null }, true],
      [{ toolId: null, toolSurface: "other" }, false],
      [{ toolId: null, third: legacy(0) }, false],
      [{ toolId: null, silent: true }, false],
      [{ toolId: null, a: legacy(7201) }, false],
      [{ toolId: null, toolTimes: before }, false],
      [{ hookId: null, hookTimes: before }, false],
    ] as const) {
      const { broker, human, wire, survivor } = await held(start, variant);
      const row = (await agents(human)).find((e) => e.id === survivor);
      expect(row?.delivery_note).toBe(possible ? "possible_split" : "no_push");
      expect(row).not.toHaveProperty("wake_on");
      if (possible) {
        await wire.request("rules_set", { in: ["tree:children"] });
        const hidden = await agents(await broker.human(false));
        expect(hidden.find((e) => e.id === survivor)?.delivery_note).toBe("no_push");
        expect(JSON.stringify(hidden)).not.toContain(tool);
      }
      await broker.target.stop();
      database(broker, (db) => history(db));
    }
  }, 60_000);

  test("zone discovery without session ids shows the hook and only the active MCP wake after reconnect", async () => {
    const { broker, token, id, survivor, b } = await seed(start, { toolId: null, hookId: null });
    const first = await resume(broker, token, { instance });
    await first.wire.request("wake", { via: "channels" });
    // Restart with the waker connected so its wake survives the next disconnect in restart grace.
    await broker.target.stop();
    await broker.closeWires();
    await broker.target.start();
    const { wire, endpoint } = await resume(broker, token, { instance });
    expect(endpoint.id).toBe(id);
    await wire.request("wake", { via: "channels" });
    const human = await broker.human();
    const check = async (reconnected: boolean) => {
      const [list, peers] = await discovery(human);
      for (const address of [tool, hook]) {
        const view = list.find((e) => e.address === address)!;
        const peer = peers.find((e) => e.address === address)!;
        const active = address === (reconnected ? hook : tool);
        const hookOnly = !reconnected && address === hook;
        expect(view).toMatchObject({ id: address === tool ? id : survivor, presence: "online", wake: active ? "channels" : null });
        expect(view.wake_note).toBe(hookOnly ? "no_tool_surface" : undefined);
        expect(view).not.toHaveProperty("wake_on");
        expect(peer).not.toHaveProperty("wake_on");
        expect(peerPresenceText(peer)).toBe(hookOnly ? "online (turn, no MCP)" : "online");
      }
    };
    await check(false);
    await wire.close();
    await waitFor(async () => {
      const { agents } = await human.request<{ agents: { id: string; connections: number }[] }>("agents");
      return agents.find((e) => e.id === id)?.connections === 0;
    }, "old tool disconnect");
    const next = await broker.agent("coordinator", "claude-code", { instance: "next" }, claim(b, null));
    expect(next.id).toBe(survivor);
    await next.request("wake", { via: "channels" });
    await check(true);
    await broker.target.stop();
    database(broker, (db) => {
      history(db);
      expect(stored(db, id)).toMatchObject({ harness_session: null, connections: 0, wakers: 0, wake: "channels" });
      expect(stored(db, survivor)).toMatchObject({ harness_session: null, connections: 1, wakers: 1, wake: "channels" });
    });
  });

  test("discovery distinguishes a blocked split from a lone hook", async () => {
    const { broker, human, wire, survivor, a, b, key, token } = await held(start, { ...resumedRows(), hookRules: true });
    const solo = await broker.hook({ handle: "solo", ...claim(`pid:${process.ppid}:solo`, null) });
    await solo.close();
    await wire.request("rules_set", { in: ["tree:children"] });
    expect(await direct(broker, b, harness)).toMatchObject({ id: survivor, wake: null });
    const visible = await discovery(human);
    expect(visible[0].find((e) => e.address === hook)).toMatchObject({ wake: null });
    expect(visible[1].find((e) => e.address === hook)).toMatchObject({ reason: expect.any(String) });
    for (const rows of visible) {
      expect(rows.find((e) => e.address === hook)).toMatchObject({ wake_note: "split", wake_on: tool });
      const lone = rows.find((e) => e.address === "local/solo");
      expect(lone).toMatchObject({ wake_note: "no_tool_surface" });
      expect(lone).not.toHaveProperty("wake_on");
    }
    const hidden = await discovery(await broker.human(false));
    for (const rows of hidden) {
      expect(JSON.stringify(rows)).not.toContain(tool);
      const row = rows.find((e) => e.address === hook);
      expect(row).toMatchObject({ wake_note: "split" });
      expect(row).not.toHaveProperty("wake_on");
    }
    for (const secret of [a, b, key, harness, token]) expect(JSON.stringify([visible, hidden])).not.toContain(secret);
    await wire.request("rules_set", { in: ["*"] });
    expect(await direct(broker, b, harness)).toMatchObject({ id: survivor, address: hook, wake });
    await noNote(human);
    const { legacy } = observation();
    for (const variant of [{ silent: true }, { third: legacy(0) }, { hookId: null }]) {
      const pair = await held(start, variant);
      await noNote(pair.human);
      await pair.broker.target.stop();
    }
    await draining(start);
  }, 60_000);

  test("a one-second render difference joins only with an equal harness session id", async () => {
    const { a, legacy } = observation();
    const b = legacy(3601);
    for (const [toolId, hookId] of [
      [null, null],
      [null, harness],
      [harness, null],
      [harness, "other"],
      [harness, harness],
    ] as const) {
      const broker = await start();
      const agent = await broker.agent("tool", "claude-code", { instance }, claim(a, toolId));
      const endpoint = await direct(broker, b, hookId);
      if (toolId && toolId === hookId) expect(endpoint.id).toBe(agent.id);
      else expect(endpoint.id).not.toBe(agent.id);
      await broker.target.stop();
      database(broker, (db) => {
        history(db);
        expect(stored(db, agent.id)).toMatchObject(literal(a));
        if (endpoint.id !== agent.id) expect(stored(db, endpoint.id)).toMatchObject(literal(b));
      });
    }
    await noRepair(start, { a, b, hookId: null });
    await noRepair(start, { a, b, toolId: "other" });
    await heals(start, { a, b });
    await heals(start, { a, b: legacy(3599) });
  });
});
