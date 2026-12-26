import { afterAll, beforeAll, beforeEach, describe, expect, setDefaultTimeout, test } from "bun:test";
import { join } from "node:path";
import { PROTOCOL } from "@scp-dev/core";
import { Miniflare } from "miniflare";
import { script } from "./harness";
import type { RowsCall, RowsCost } from "./worker/rows-entry";

setDefaultTimeout(120_000);

/**
 * The hub on workerd's SQLite, which counts rows read and written as Durable Object storage bills them. The account keeps the same few
 * active agents while its old offline ones grow tenfold, so what a call reads must not grow.
 */
const SIZES = [2_000, 20_000];
const MACHINES = 10;
const ACTIVE = 40;
const START = Date.now();
const HOUR = 3_600_000;
const DAY = 24 * HOUR;

const iso = (at: number) => new Date(at).toISOString();

function view(i: number, extra: Record<string, unknown> = {}): Record<string, unknown> {
  const active = i < ACTIVE / MACHINES;
  const at = active ? START : START - (2 + (i % 27)) * DAY;
  return {
    address: `local/a${i}`,
    kind: "agent",
    harness: "claude-code",
    presence: !active ? "offline" : i % 2 ? "hibernated" : "online",
    wake: active && i % 2 ? "hook:claude-bg" : null,
    last_seen: iso(at),
    active_at: iso(at),
    parent_ep: null,
    depth: 0,
    ...extra,
  };
}

let mf: Miniflare;

beforeAll(async () => {
  mf = new Miniflare({
    modules: true,
    script: await script(join(import.meta.dir, "worker/rows-entry.ts")),
    compatibilityDate: "2026-06-01",
    compatibilityFlags: ["nodejs_compat"],
    durableObjects: { ROWS: { className: "RowsHub", useSQLite: true } },
  });
});

afterAll(() => mf?.dispose());

async function account(size: number) {
  const run = async (...calls: RowsCall[]): Promise<RowsCost[]> => {
    const res = await mf.dispatchFetch(`http://rows/${size}`, { method: "POST", body: JSON.stringify(calls) });
    if (!res.ok) throw new Error(await res.text());
    return (await res.json()) as RowsCost[];
  };
  await run({ now: START, run: "open" });
  const each = size / MACHINES;
  for (let m = 0; m < MACHINES; m++) {
    const socket = `m${m}`;
    await run({ connect: socket }, { socket, method: "hello", params: { protocol: PROTOCOL, machine: socket, bridge: true } });
    const parts = Math.ceil(each / 200);
    for (let p = 0; p < parts; p++) {
      const endpoints = Array.from({ length: Math.min(200, each - p * 200) }, (_, i) => view(p * 200 + i));
      await run({ socket, method: "mirror", params: { endpoints, sync: { id: socket, part: p + 1, parts } } });
    }
  }
  await run({ connect: "cli" }, { socket: "cli", method: "hello", params: { protocol: PROTOCOL, machine: "cli", claim: { handle: "lead" } } });
  await run({ sql: `UPDATE endpoints SET waking_until = ${START + HOUR} WHERE remote IN ('m0/a1', 'm1/a1', 'm2/a1')` });
  // workerd drops the small account's idle object when the large one takes long to build, so every run measures objects started afresh
  await mf.unsafeEvictDurableObject("", "RowsHub", { name: `/${size}` });
  return { run };
}

const accounts: Awaited<ReturnType<typeof account>>[] = [];
beforeAll(async () => {
  for (const size of SIZES) accounts.push(await account(size));
});

/** workerd may drop one account's idle object between two tests, and its hub's memory with it, so every test starts from hubs opened afresh */
beforeEach(async () => {
  for (const { run } of accounts) await run({ run: "open" });
});

const mirror = (i: number, extra: Record<string, unknown> = {}): RowsCall => ({ socket: "m3", method: "mirror", params: { endpoints: [view(i, extra)] } });

/** calls after which a hub has noted three agents as active in memory, both senders and the receiver, so list, watch and peers also look those up by id */
const activity: RowsCall[] = [
  { socket: "m0", method: "event", params: { from: "a0", kind: "tool", tool: "Bash", summary: "ls" } },
  { socket: "cli", method: "send", params: { to: "m1/a0", body: "hello" } },
];

describe("rows a hub call reads and writes", () => {
  /** what the last call costs each account, after the others in the same request */
  const read = async (...calls: RowsCall[]) => {
    const costs = [];
    for (const { run } of accounts) costs.push((await run(...calls)).at(-1)!);
    return costs;
  };

  test("a frame's calls read a few rows at any size", async () => {
    for (const call of [
      { run: "nextAlarm" },
      { socket: "cli", method: "status", params: { state: "working", note: "on it" } },
      ...activity,
    ] satisfies RowsCall[])
      for (const { read: rows } of await read(call)) expect([call, rows < 40]).toEqual([call, true]);
  });

  test("list, watch and peers read the agents they show, not the ones they leave out", async () => {
    for (const [socket, method] of [
      ["cli", "list"],
      ["cli", "watch"],
      ["cli", "peers"],
      ["m0", "list"],
      ["m0", "watch"],
    ] as const) {
      const [small, large] = await read(...activity, { socket, method });
      const result = large!.result as { endpoints?: unknown[]; peers?: unknown[] };
      const shown = result.endpoints ?? result.peers!;
      expect(shown.length).toBeGreaterThanOrEqual(ACTIVE);
      expect([method, large!.read]).toEqual([method, small!.read]);
      expect(large!.read).toBeLessThan(8 * shown.length);
    }
  });

  test("a wake, a connection and an agent in regular contact write no row for the active index, activity an hour past the last contact writes one", async () => {
    const written = async (call: RowsCall) => (await read(call)).map((c) => c.written);
    const wake = (until: number | null): RowsCall => ({
      sql: `UPDATE endpoints SET waking_until = ${until} WHERE id = (SELECT id FROM endpoints WHERE remote = 'm3/a1')`,
    });
    expect(await written(wake(START + HOUR))).toEqual([2, 2]);
    expect(await written(wake(null))).toEqual([1, 1]);
    expect(await written(mirror(0, { presence: "offline" }))).toEqual([1, 1]);
    const at = iso(START + 1000);
    expect(await written(mirror(0, { last_seen: at, active_at: at }))).toEqual([2, 2]);
    expect(await written({ now: START + 3 * HOUR, ...mirror(0, { last_seen: at, active_at: iso(START + HOUR) }) })).toEqual([1, 1]);
    expect(await written(mirror(0, { last_seen: at, active_at: iso(START + 2 * HOUR) }))).toEqual([2, 2]);
  });

  /** the drops and the opens are one request: a restart in between would build the indexes before the open that is measured */
  test("a store from before the indexes reads each endpoint once per index, at its first open only", async () => {
    for (const [i, { run }] of accounts.entries()) {
      const [, , first, later] = await run(
        { sql: "DROP INDEX endpoints_other" },
        { sql: "DROP INDEX endpoints_active_mirrored" },
        { run: "open" },
        { run: "open" },
      );
      expect(first!.read).toBeLessThan(2 * SIZES[i]! + 500);
      expect(first!.written).toBeLessThan(10);
      expect(later!.read).toBeLessThan(500);
      expect(later!.written).toBe(0);
    }
  });
});
