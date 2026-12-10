import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import type { RelayClient } from "@scp-dev/broker";
import type { EndpointView } from "@scp-dev/core";
import { compatProgram, PARTS_COMPAT_FIXTURE, PARTS_COMPAT_VERSION } from "./compat";
import { compatConformance, machineBrokers } from "./environment";
import { ensureBuilt, Machine } from "./machines";
import { enabled, ProcessTarget, targetNames, waitFor } from "./targets";
import { Wire } from "./wire";

const PART_VIEWS = 4096;
const PART_BYTES = 261120;
const SYNC_ENDPOINTS = 65536;
/** a broker that links while big holds 6030 rows takes them all in first */
const LINK_MS = 60000;

type Announcement = { machine: string; endpoints: { address: string; presence: string }[]; full: boolean; sync?: { id: string; part: number; parts: number } };
type Delivery = { seq: number; endpoint: string; message: { id: string; body: { text: string } } };

const view = (handle: string, extra: object = {}) => ({
  address: `me/${handle}`,
  kind: "agent",
  harness: "cli",
  presence: "online",
  tree: handle,
  parent_ep: null,
  depth: 0,
  ...extra,
});
/** `hibernated` agents waiting on a machine waker and `live` online ones */
const rows = (hibernated: number, live: number, prefix = "") => [
  ...Array.from({ length: hibernated }, (_, i) => view(`${prefix}h${i}`, { presence: "hibernated", wake: "hook:vm" })),
  ...Array.from({ length: live }, (_, i) => view(`${prefix}live${i}`)),
];

/** `list` as one full mirror in sync parts of at most `size` views */
async function mirror(wire: Wire, list: object[], id: string, size = 1000) {
  const parts = Math.ceil(list.length / size);
  for (let i = 0; i < parts; i++)
    await wire.result("mirror", { endpoints: list.slice(i * size, (i + 1) * size), full: i === 0, sync: { id, part: i + 1, parts } });
}

/** the `endpoints` notifications of `machine` up to the last part of the newest list */
async function listed(wire: Wire, machine: string, rows: number) {
  return await waitFor(
    () => {
      const sent = (wire.notifications("endpoints") as Announcement[]).filter((frame) => frame.machine === machine);
      const last = sent.at(-1);
      if (!last || (last.sync && last.sync.part !== last.sync.parts)) return null;
      const start = last.sync ? sent.findLastIndex((frame) => frame.sync?.id === last.sync!.id && frame.sync.part === 1) : sent.length - 1;
      const list = sent.slice(start);
      return list.reduce((sum, frame) => sum + frame.endpoints.length, 0) >= rows ? list : null;
    },
    `${machine}'s list`,
    60000,
  );
}

/** every endpoint a broker lists, read over a claimed agent's socket */
const peers = async (client: RelayClient) => (await client.request<{ endpoints: EndpointView[] }>("list", { all: true })).endpoints;

const withinBounds = (frames: Announcement[]) => {
  for (const frame of frames) {
    expect(frame.endpoints.length).toBeLessThanOrEqual(PART_VIEWS);
    expect(frame.endpoints.reduce((sum, row) => sum + new TextEncoder().encode(JSON.stringify(row)).length + 1, 0)).toBeLessThanOrEqual(PART_BYTES);
  }
};

describe.each(targetNames)("%s endpoint lists past one part", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  const target = new ProcessTarget(name);
  const machines: Machine[] = [];
  const sockets: Wire[] = [];
  const connect = async (token: string) => {
    const wire = await Wire.connect(target.url, token);
    sockets.push(wire);
    return wire;
  };
  const account = async () => (await target.mint(`parts-${crypto.randomUUID().slice(0, 8)}`, "ada", { device: true })).token;
  beforeAll(async () => {
    ensureBuilt();
    await target.start();
  }, 60000);
  afterAll(async () => {
    const results = await Promise.allSettled([...sockets.map((socket) => socket.close()), ...machines.map((m) => m.stop())]);
    await target.stop();
    const errors = results.filter((result) => result.status === "rejected").map((result) => result.reason);
    if (errors.length) throw new AggregateError(errors, "fixture cleanup failed");
  });

  test("a fresh broker lists every reachable row of a machine with 6000 hibernated and 30 live agents, and a send reaches a live one", async () => {
    const token = await account();
    const big = await connect(token);
    await big.hello({ machine: "big", bridge: true });
    await mirror(big, rows(6000, 30), "big-1");
    await big.result("subscribe", { after: 0 });
    const fresh = new Machine("fresh", target, token);
    machines.push(fresh);
    await fresh.start({ linkMs: LINK_MS });
    const ada = await fresh.claim("ada");
    const seen = await waitFor(
      async () => {
        const list = (await peers(ada)).filter((row) => /^[a-z0-9-]+\/big\//.test(row.address));
        return list.length === 6030 ? list : null;
      },
      "6030 rows of big on the fresh broker",
      60000,
    );
    expect(seen.filter((row) => row.presence === "hibernated")).toHaveLength(6000);
    const sent = await fresh.send("ada", "big/live7", "across the parts");
    expect(sent.deliveries).toHaveLength(1);
    const delivery = await waitFor(() => (big.notifications("deliver") as Delivery[]).find((d) => d.message.id === sent.id), "the delivery on big");
    expect(delivery.endpoint).toBe("big/live7");
    expect(delivery.message.body.text).toBe("across the parts");
  }, 180000);

  test("a hello that asks for parts names the machines past one part in follow and sends them right after it in bounded parts", async () => {
    const token = await account();
    const big = await connect(token);
    await big.hello({ machine: "big", bridge: true });
    await mirror(big, rows(6000, 30), "big-1");
    const small = await connect(token);
    await small.hello({ machine: "small", bridge: true });
    await small.result("mirror", { endpoints: rows(0, 3), full: true });
    const paged = await connect(token);
    const hello = await paged.hello({ machine: "paged", bridge: true, parts: true });
    expect(hello.capabilities).toContain("endpoint_parts");
    expect(hello.follow).toEqual(["big"]);
    expect((hello.endpoints as { machine: string }[]).map((row) => row.machine)).toEqual(["small", "small", "small"]);
    const frames = await listed(paged, "big", 6030);
    expect(frames.length).toBeGreaterThan(1);
    expect(frames.map((frame) => frame.full)).toEqual(frames.map((_, i) => i === 0));
    expect(frames.map((frame) => frame.sync?.part)).toEqual(frames.map((_, i) => i + 1));
    withinBounds(frames);
    expect(paged.frames.findIndex((frame) => frame.id !== undefined && frame.result === hello)).toBeLessThan(
      paged.frames.findIndex((frame) => frame.method === "endpoints"),
    );
    const old = await connect(token);
    const single = await old.hello({ machine: "old", bridge: true });
    expect(single.follow).toBeUndefined();
    expect((single.endpoints as unknown[]).length).toBe(6033);
  }, 120000);

  test("a full announcement past one part reaches a bridge that knows no parts with full on its first part only, and a linked broker marks what a later list left out offline", async () => {
    const token = await account();
    const watcher = await connect(token);
    await watcher.hello({ machine: "watcher", bridge: true });
    const linked = new Machine("linked", target, token);
    machines.push(linked);
    await linked.start();
    const probe = await linked.claim("probe");
    const big = await connect(token);
    await big.hello({ machine: "big", bridge: true });
    await mirror(big, rows(6000, 30), "big-1");
    const frames = await listed(watcher, "big", 6030);
    expect(frames.length).toBeGreaterThan(1);
    expect(frames.map((frame) => frame.full)).toEqual(frames.map((_, i) => i === 0));
    withinBounds(frames);
    await waitFor(
      async () => (await peers(probe)).filter((row) => /^[a-z0-9-]+\/big\//.test(row.address)).length === 6030,
      "6030 rows on the linked broker",
      60000,
    );
    await mirror(big, rows(5000, 30), "big-2");
    const shown = await waitFor(
      async () => {
        const list = (await peers(probe)).filter((row) => /^[a-z0-9-]+\/big\//.test(row.address));
        return list.filter((row) => row.presence === "hibernated").length === 5000 ? list : null;
      },
      "5000 hibernated rows on the linked broker",
      60000,
    );
    expect(shown.filter((row) => /^[a-z0-9-]+\/big\/h5\d{3}$/.test(row.address)).every((row) => row.presence !== "hibernated")).toBe(true);
    expect(shown.filter((row) => row.presence === "online")).toHaveLength(30);
  }, 180000);

  test("a sync carries at most 65536 endpoints: the part past it is too_large and applies nothing", async () => {
    const token = await account();
    const big = await connect(token);
    await big.hello({ machine: "big", bridge: true });
    const list = Array.from({ length: SYNC_ENDPOINTS + 1 }, (_, i) => ({ address: `me/e${i}`, kind: "agent" }));
    const parts = Math.ceil(list.length / PART_VIEWS);
    for (let i = 0; i < parts - 1; i++)
      await big.result(
        "mirror",
        { endpoints: list.slice(i * PART_VIEWS, (i + 1) * PART_VIEWS), full: i === 0, sync: { id: "cap", part: i + 1, parts } },
        120000,
      );
    const refused = await big.call("mirror", { endpoints: list.slice((parts - 1) * PART_VIEWS), full: false, sync: { id: "cap", part: parts, parts } }, 120000);
    expect(refused.error?.data.code).toBe("too_large");
    expect(refused.error?.message).toBe("mirror sync has too many endpoints");
    const observer = await connect(token);
    await observer.hello({ observe: true });
    const all = (await observer.result<{ endpoints: { address: string }[] }>("list", { all: true }, 120000)).endpoints.filter((row) =>
      row.address.includes("/big/"),
    );
    expect(all).toHaveLength(SYNC_ENDPOINTS);
  }, 1200000);
});

describe.each(targetNames)(`%s CLI ${PARTS_COMPAT_VERSION} broker and endpoint lists in parts`, (name) => {
  if (name === "docker" || !compatConformance || !enabled(name) || machineBrokers) {
    test.skip(!compatConformance ? "requires SCP_CONFORMANCE_COMPAT=1" : machineBrokers ? "a pinned broker runs on its own program" : "requires SCP_RELAY_BIN");
    return;
  }
  const target = new ProcessTarget(name);
  const machines: Machine[] = [];
  const sockets: Wire[] = [];
  let program: string[];
  let cleanupInstall: (() => void) | undefined;
  beforeAll(async () => {
    const install = await compatProgram(PARTS_COMPAT_FIXTURE, PARTS_COMPAT_VERSION);
    program = install.program;
    cleanupInstall = install.cleanup;
    ensureBuilt();
    await target.start();
  }, 180000);
  afterAll(async () => {
    const results = await Promise.allSettled([...sockets.map((socket) => socket.close()), ...machines.map((m) => m.stop())]);
    try {
      await target.stop();
    } finally {
      cleanupInstall?.();
    }
    const errors = results.filter((result) => result.status === "rejected").map((result) => result.reason);
    if (errors.length) throw new AggregateError(errors, "fixture cleanup failed");
  });

  test("a linked old broker ends with every row of a full announcement in parts; a fresh one refuses the machine at hello until its next full list", async () => {
    const { token } = await target.mint(`old-${crypto.randomUUID().slice(0, 8)}`, "ada", { device: true });
    const linked = new Machine("linked", target, token, program);
    machines.push(linked);
    await linked.start();
    const probe = await linked.claim("probe");
    const big = await Wire.connect(target.url, token);
    sockets.push(big);
    await big.hello({ machine: "big", bridge: true });
    await mirror(big, rows(6000, 30), "big-1");
    const shown = await waitFor(
      async () => {
        const list = (await peers(probe)).filter((row) => row.address.startsWith("me/big/"));
        return list.length === 6030 && list.filter((row) => row.presence === "hibernated").length === 6000 ? list : null;
      },
      "6030 rows of big on the old broker",
      60000,
    );
    expect(shown.filter((row) => row.presence === "online")).toHaveLength(30);
    const fresh = new Machine("fresh", target, token, program);
    machines.push(fresh);
    await fresh.start({ linkMs: LINK_MS });
    const other = await fresh.claim("other");
    await waitFor(async () => (await peers(other)).some((row) => row.address === "me/linked/probe"), "the small machine on the fresh old broker");
    expect((await peers(other)).filter((row) => row.address.startsWith("me/big/"))).toEqual([]);
    await mirror(big, rows(6000, 30), "big-2");
    await waitFor(
      async () => (await peers(other)).filter((row) => row.address.startsWith("me/big/")).length === 6030,
      "6030 rows of big on the fresh old broker after the next full list",
      60000,
    );
  }, 240000);
});
