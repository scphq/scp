// biome-ignore-all lint/suspicious/noExplicitAny: JSON-RPC results are untyped wire data
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { PROTOCOL } from "@scp-dev/core";
import { Browser, type Relay, startRelay } from "./harness";

/**
 * The real Worker and OrgHub in workerd, which holds Durable Object SQLite to its limits (100 bound parameters, 100 KB statements,
 * LIKE patterns, value size), driven through bridges at org scale.
 */
const MACHINES = Number(process.env.SCALE_MACHINES ?? 10);
const PER_MACHINE = Number(process.env.SCALE_PER_MACHINE ?? 200);
const MESSAGES = Number(process.env.SCALE_MESSAGES ?? 1000);
const HOUR = 3_600_000;

let relay: Relay;

beforeAll(async () => {
  relay = await startRelay();
}, 30_000);

afterAll(async () => {
  await relay?.dispose();
});

class Rpc {
  private next = 1;
  private readonly waiting = new Map<number, { resolve: (v: any) => void; reject: (e: Error) => void }>();
  bytes = 0;
  largest = 0;
  readonly notes: any[] = [];
  private constructor(private readonly ws: WebSocket) {
    ws.addEventListener("message", (event) => {
      const text = String(event.data);
      this.bytes += text.length;
      this.largest = Math.max(this.largest, text.length);
      const frame = JSON.parse(text);
      if (frame.method) this.notes.push(frame);
      const pending = frame.id === undefined || frame.id === null ? undefined : this.waiting.get(frame.id);
      if (!pending) return;
      this.waiting.delete(frame.id);
      if (frame.error) pending.reject(new Error(JSON.stringify(frame.error)));
      else pending.resolve(frame.result);
    });
  }
  static async open(origin: string, token: string): Promise<Rpc> {
    const ws = new WebSocket(`${origin.replace(/^http/, "ws")}/v1/relay/ws`, { headers: { authorization: `Bearer ${token}` } } as never);
    await new Promise<void>((resolve, reject) => {
      ws.addEventListener("open", () => resolve());
      ws.addEventListener("error", () => reject(new Error("socket failed")));
    });
    return new Rpc(ws);
  }
  call(method: string, params: unknown = {}): Promise<any> {
    const id = this.next++;
    this.ws.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }));
    return new Promise((resolve, reject) => {
      this.waiting.set(id, { resolve, reject });
      setTimeout(() => {
        if (this.waiting.delete(id)) reject(new Error(`${method} timed out`));
      }, 60_000);
    });
  }
  close(): void {
    this.ws.close();
  }
}

function view(machine: string, i: number, now: number): Record<string, unknown> {
  const root = i % 20 === 0;
  const live = i % 10 === 0;
  const active = live ? now : now - (i % 3 === 0 ? 30 * 60_000 : 6 * HOUR);
  return {
    address: `local/a${i}`,
    kind: "agent",
    harness: "claude-code",
    model: "opus",
    cwd: `/home/dev/${machine}/project-${i % 13}`,
    labels: { machine, role: "worker" },
    title: `task ${i} on ${machine}`,
    status: live ? { state: "working", note: "on it" } : null,
    presence: live ? "online" : "hibernated",
    last_seen: new Date(active).toISOString(),
    wake: live ? null : "hook:claude-bg",
    active_at: new Date(active).toISOString(),
    tree: root ? `a${i}` : `a${i - (i % 20)}`,
    parent_ep: root ? null : `a${i - (i % 20)}`,
    depth: root ? 0 : 1,
    parent_addr: null,
    rules: null,
    caps: null,
    incarnation: `${(i * 7919 + machine.length).toString(16).padStart(24, "0")}.0`,
  };
}

async function deviceLogin(browser: Browser, label: string): Promise<string> {
  const start = (await (
    await relay.fetch("/v1/device/code", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ label }) })
  ).json()) as { device_code: string; verification_uri_complete: string };
  const link = new URL(start.verification_uri_complete);
  const page = await (await browser.get(link.pathname + link.search)).text();
  const form = /<form[^>]*method="post" action="\/device"[^>]*>([\s\S]*?)<\/form>/.exec(page)![1]!;
  const fields = Object.fromEntries([...form.matchAll(/<input type="hidden" name="([^"]+)" value="([^"]*)">/g)].map((m) => [m[1]!, m[2]!]));
  await browser.post("/device", { ...fields, action: "approve" });
  const issued = await relay.fetch("/v1/device/token", { method: "POST", body: JSON.stringify({ device_code: start.device_code }) });
  return ((await issued.json()) as { access_token: string }).access_token;
}

describe(`the hosted hub in workerd at scale (${MACHINES} machines of ${PER_MACHINE} agents, ${MESSAGES} messages)`, () => {
  test("bridges, clients and the dashboard all work", async () => {
    const owner = new Browser(relay);
    await owner.signIn("scale-owner@example.com");
    await owner.post("/orgs", { handle: "scaleco" });
    await owner.get("/orgs/scaleco");
    const token = await deviceLogin(owner, "fleet");
    const origin = await relay.listening();
    const now = Date.now();
    const timings: Record<string, number> = {};
    const timed = async <T>(label: string, fn: () => Promise<T>): Promise<T> => {
      const started = performance.now();
      const result = await fn();
      timings[label] = Math.round(performance.now() - started);
      return result;
    };

    const bridges: Rpc[] = [];
    await timed("seed bridges", async () => {
      for (let m = 0; m < MACHINES; m++) {
        const bridge = await Rpc.open(origin, token);
        await bridge.call("hello", { protocol: PROTOCOL, machine: `m${m}`, bridge: true });
        const views = Array.from({ length: PER_MACHINE }, (_, i) => view(`m${m}`, i, now));
        const parts = Math.ceil(views.length / 100);
        for (let p = 0; p < parts; p++)
          await bridge.call("mirror", { endpoints: views.slice(p * 100, (p + 1) * 100), sync: { id: `sync_m${m}`, part: p + 1, parts } });
        await bridge.call("subscribe", { after: 0 });
        bridges.push(bridge);
      }
    });
    const roots = Math.floor(PER_MACHINE / 20);
    await timed("seed messages", async () => {
      const sends: Promise<unknown>[] = [];
      for (let i = 0; i < MESSAGES; i++) {
        const from = i % MACHINES;
        sends.push(
          bridges[from]!.call("forward", {
            from: `a${(i % roots) * 20}`,
            params: { to: `m${(from + 1 + (i % (MACHINES - 1))) % MACHINES}/a${((i * 7) % roots) * 20}`, body: `message ${i}` },
          }),
        );
        if (i % 10 === 0) sends.push(bridges[from]!.call("event", { from: `a${(i % roots) * 20}`, kind: "tool", tool: "Bash", summary: `step ${i}` }));
        if (sends.length >= 50) await Promise.all(sends.splice(0));
      }
      await Promise.all(sends);
    });

    const client = await Rpc.open(origin, token);
    await client.call("hello", { protocol: PROTOCOL, machine: "cli", claim: { handle: "lead" } });
    const watched = await timed("watch", () => client.call("watch"));
    expect(watched.endpoints.length).toBeGreaterThan(MACHINES * (PER_MACHINE / 10));
    const all = await timed("snapshot all", () => client.call("snapshot", { all: true, historic: true }));
    expect(all.endpoints.length).toBeGreaterThanOrEqual(MACHINES * PER_MACHINE);
    await timed("list all", () => client.call("list", { all: true, historic: true }));
    await timed("log", () => client.call("log", { limit: 1000 }));
    await timed("peers", () => client.call("peers", { all: true, historic: true }));
    await timed("bridge watch", () => bridges[0]!.call("watch"));
    await timed("mirror resync", async () => {
      const views = Array.from({ length: PER_MACHINE }, (_, i) => view("m0", i, now));
      await bridges[0]!.call("mirror", { endpoints: views, full: true });
    });
    const fresh = await Rpc.open(origin, token);
    const hello = await timed("new bridge hello", () => fresh.call("hello", { protocol: PROTOCOL, machine: `m${MACHINES}`, bridge: true }));
    expect(hello.endpoints.length).toBeGreaterThan(0);
    for (const path of ["", "/sessions", "/activity", "/graph", "/graph/full"]) {
      const res = await timed(`page ${path || "/"}`, () => owner.get(`/orgs/scaleco${path}`));
      expect(res.status).toBe(200);
      await res.text();
    }
    if (process.env.SCALE_REPORT) console.table(timings);
    for (const socket of [...bridges, client, fresh]) socket.close();
  }, 600_000);
});

const TOPIC_SUBSCRIBERS = Number(process.env.SCALE_TOPIC_SUBSCRIBERS ?? 500);

describe(`the hosted hub in workerd fanning one publish out to ${TOPIC_SUBSCRIBERS} subscribers`, () => {
  test("every subscriber on five machines gets the message through its bridge", async () => {
    const owner = new Browser(relay);
    await owner.signIn("topics-owner@example.com");
    await owner.post("/orgs", { handle: "topicco" });
    await owner.get("/orgs/topicco");
    const token = await deviceLogin(owner, "fleet");
    const origin = await relay.listening();
    const now = Date.now();
    const root = (handle: string) => ({
      ...view("x", 0, now),
      address: `me/${handle}`,
      tree: handle,
      parent_ep: null,
      depth: 0,
      presence: "online",
      wake: null,
    });
    const publisher = await Rpc.open(origin, token);
    await publisher.call("hello", { protocol: PROTOCOL, machine: "pub", bridge: true, topics: true });
    await publisher.call("mirror", { endpoints: [root("p")], full: true });
    await publisher.call("subscribe", { after: 0 });
    await publisher.call("topic_forward", { from: "p", method: "topic_create", params: { topic: "topicco/#all", open: "org", subscribe: false } });
    const machines = 5;
    const per = Math.ceil(TOPIC_SUBSCRIBERS / machines);
    const bridges: Rpc[] = [];
    for (let m = 0; m < machines; m++) {
      const bridge = await Rpc.open(origin, token);
      await bridge.call("hello", { protocol: PROTOCOL, machine: `s${m}`, bridge: true, topics: true });
      await bridge.call("mirror", { endpoints: Array.from({ length: per }, (_, i) => root(`s${i}`)), full: true });
      await bridge.call("subscribe", { after: 0 });
      const subscribes: Promise<unknown>[] = [];
      for (let i = 0; i < per; i++) subscribes.push(bridge.call("topic_forward", { from: `s${i}`, method: "subscribe", params: { topic: "topicco/#all" } }));
      await Promise.all(subscribes);
      bridges.push(bridge);
    }
    const started = performance.now();
    const sent = await publisher.call("topic_forward", { from: "p", method: "publish", params: { topic: "topicco/#all", body: "to everyone" } });
    const publishMs = Math.round(performance.now() - started);
    expect(sent.reached + sent.queued).toBe(per * machines);
    expect(sent.refused).toBe(0);
    const delivered = () => bridges.reduce((n, b) => n + b.notes.filter((f) => f.method === "deliver" && f.params.message.id === sent.id).length, 0);
    const deadline = Date.now() + 30_000;
    while (delivered() < per * machines && Date.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 20));
    const allMs = Math.round(performance.now() - started);
    expect(delivered()).toBe(per * machines);
    if (process.env.SCALE_REPORT) console.table({ subscribers: per * machines, publishMs, allDeliveredMs: allMs });
    for (const socket of [publisher, ...bridges]) socket.close();
  }, 300_000);
});

const BIG_ROWS = (process.env.SCALE_BIG_ROWS ?? "8000,20000").split(",").map(Number);

describe.each(BIG_ROWS)("the hosted hub in workerd with one machine of %i rows", (rows) => {
  test("a fresh bridge that asks for parts lists every row in frames within one part, and one that does not gets one list", async () => {
    const owner = new Browser(relay);
    const handle = `big${rows}`;
    await owner.signIn(`${handle}-owner@example.com`);
    await owner.post("/orgs", { handle });
    await owner.get(`/orgs/${handle}`);
    const token = await deviceLogin(owner, "fleet");
    const origin = await relay.listening();
    const now = Date.now();
    const timings: Record<string, number> = { rows };
    const big = await Rpc.open(origin, token);
    await big.call("hello", { protocol: PROTOCOL, machine: "big", bridge: true });
    const watcher = await Rpc.open(origin, token);
    await watcher.call("hello", { protocol: PROTOCOL, machine: "watcher", bridge: true, parts: true });
    const views = Array.from({ length: rows }, (_, i) => view("big", i, now));
    const parts = Math.ceil(rows / 500);
    let started = performance.now();
    for (let p = 0; p < parts; p++)
      await big.call("mirror", { endpoints: views.slice(p * 500, (p + 1) * 500), full: p === 0, sync: { id: "sync_big", part: p + 1, parts } });
    timings.mirror = Math.round(performance.now() - started);
    const fresh = await Rpc.open(origin, token);
    started = performance.now();
    const hello = await fresh.call("hello", { protocol: PROTOCOL, machine: "fresh", bridge: true, parts: true });
    expect(hello.follow).toEqual(["big"]);
    const count = () => hello.endpoints.length + fresh.notes.filter((f) => f.method === "endpoints").reduce((sum, f) => sum + f.params.endpoints.length, 0);
    while (count() < rows && performance.now() - started < 60_000) await Bun.sleep(10);
    timings.pagedHello = Math.round(performance.now() - started);
    timings.pagedFrames = fresh.notes.length + 1;
    timings.pagedLargest = fresh.largest;
    expect(count()).toBeGreaterThanOrEqual(rows);
    expect(fresh.largest).toBeLessThanOrEqual(262_144);
    const single = await Rpc.open(origin, token);
    started = performance.now();
    const whole = await single.call("hello", { protocol: PROTOCOL, machine: "single", bridge: true });
    timings.singleHello = Math.round(performance.now() - started);
    timings.singleFrame = single.largest;
    expect(whole.endpoints.length).toBe(count());
    await Bun.sleep(200);
    expect(watcher.largest).toBeLessThanOrEqual(262_144);
    if (process.env.SCALE_REPORT) console.table(timings);
    for (const socket of [big, watcher, fresh, single]) socket.close();
  }, 600_000);
});
