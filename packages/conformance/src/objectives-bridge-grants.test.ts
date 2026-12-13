import { Database } from "bun:sqlite";
import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { type BridgeConfig, type Hello, RelayClient, startBroker } from "@scp-dev/broker";
import { type EndpointView, HttpObjectivesProvider, RelayCore, sha256Hex, type SqlValue } from "@scp-dev/core";
import { BrokerTarget } from "./broker/target";
import { brokerBinary, objBrokers, selectedBrokerTargets } from "./environment";
import { startReferenceProvider } from "./objectives/reference-provider";
import { enabled, ProcessTarget, targetNames, waitFor } from "./targets";

const cleanup: (() => void | Promise<void>)[] = [];
afterEach(async () => {
  for (const close of cleanup.splice(0).reverse()) await close();
});

type Item = { id: string; short_id: string; address: string; agent: string | null };
type Frame = { id: number; method: string; params: Record<string, unknown>; result?: Record<string, unknown> };

const hubName = (name: string) => name.replace(/^rust@/, "");

async function setup(name: string, options: { old?: boolean; provider?: boolean; redact?: boolean; mirror?: string[] } = {}) {
  const native = name.startsWith("rust@");
  const target = new ProcessTarget(hubName(name));
  cleanup.push(() => target.stop());
  await target.start();
  const { token } = await target.mint("acme", "ada", { device: true });
  const dir = mkdtempSync(join(tmpdir(), "scp-grant-"));
  cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
  const requests: Frame[] = [];
  const answers: Frame[] = [];
  const clockPath = join(dir, "clock");
  let time = Date.now();
  const clock = {
    get now() {
      return time;
    },
    set now(at: number) {
      time = at;
      if (native) {
        writeFileSync(`${clockPath}.tmp`, String(at));
        renameSync(`${clockPath}.tmp`, clockPath);
      }
    },
  };
  clock.now = time;
  const faults = {
    old: options.old,
    noObjectives: false,
    rebound: false,
    stale: false,
    missing: "",
    lose: false,
    unavailable: false,
    hideReads: false,
    offline: false,
    delay: false,
  };
  const delayed: (() => void)[] = [];
  let socket: WebSocket;
  class Link extends EventTarget {
    private readonly link: WebSocket;
    private readonly calls = new Set<number>();
    constructor(url: string, init: { headers: Record<string, string> }) {
      super();
      if (faults.offline) throw new Error("offline");
      socket = this.link = new WebSocket(url, init);
      for (const event of ["open", "error", "close"]) this.link.addEventListener(event, (e) => this.dispatchEvent(new Event(e.type)));
      this.link.addEventListener("message", (e) => {
        const frame: Frame = JSON.parse(String(e.data));
        const deliver = () => this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(frame) }));
        if (frame.result?.grant_maps) {
          if (faults.stale) {
            frame.result.account = "stale";
            if (!native) faults.offline = true;
            deliver();
            this.dispatchEvent(new Event("close"));
            return this.link.close();
          }
          if (faults.rebound) frame.result.grant_maps = { version: 1, binding: `b_${"0".repeat(32)}` };
          if (faults.old) delete frame.result.grant_maps;
          if (faults.noObjectives) frame.result.capabilities = [];
        }
        if (this.calls.delete(frame.id)) {
          answers.push(frame);
          if (faults.lose) {
            faults.lose = false;
            return this.link.close();
          }
        }
        if (faults.delay && frame.result?.changed !== undefined && requests.find((r) => r.id === frame.id)?.params.full === false) delayed.push(deliver);
        else deliver();
      });
    }
    get readyState() {
      return this.link.readyState;
    }
    close() {
      this.link.close();
    }
    send(data: string) {
      const frame: Frame = JSON.parse(data);
      requests.push(frame);
      if (frame.method === "bridge_grant_map") this.calls.add(frame.id);
      if (faults.missing && frame.params?.method === "obj_get") {
        const error = { message: faults.missing, data: { code: "not_found" } };
        return this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ jsonrpc: "2.0", id: frame.id, error }) }));
      }
      if ((faults.unavailable && frame.method === "bridge_grant_map") || (faults.hideReads && frame.params?.method === "obj_get")) {
        const error = { message: "retry", data: { code: "unavailable", retry_after: 0 } };
        return this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ jsonrpc: "2.0", id: frame.id, error }) }));
      }
      this.link.send(data);
    }
  }
  const provider = options.provider ? startReferenceProvider({ secret: token }) : undefined;
  if (provider) cleanup.push(() => provider.stop());
  // The process broker connects through the same fault-injecting Link as the in-process broker.
  function nativeTarget() {
    const upstream = new URL("/v1/relay/ws", target.url).href.replace(/^http/, "ws");
    let refresh: () => Promise<boolean>;
    let closingStale = false;
    const proxy = Bun.serve<{ link: Link; queued: string[] }>({
      hostname: "127.0.0.1",
      port: 0,
      fetch(request, server) {
        if (faults.offline || closingStale || request.headers.get("authorization") !== `Bearer ${token}`) return new Response(null, { status: 503 });
        const link = new Link(upstream, { headers: { Authorization: `Bearer ${token}` } });
        if (server.upgrade(request, { data: { link, queued: [] } })) return;
        link.close();
        return new Response(null, { status: 426 });
      },
      websocket: {
        open(peer) {
          const { link, queued } = peer.data;
          link.addEventListener("open", () => {
            for (const data of queued.splice(0)) link.send(data);
          });
          link.addEventListener("message", (e) => {
            const data = String((e as MessageEvent).data);
            if (!faults.stale || !JSON.parse(data).result?.grant_maps) return peer.send(data);
            closingStale = true;
            peer.cork(() => {
              peer.send(data);
              peer.close(1000);
            });
          });
          link.addEventListener("close", () => {
            if (!closingStale) peer.close(1000);
          });
          link.addEventListener("error", () => peer.close(1011));
        },
        message(peer, data) {
          const { link, queued } = peer.data;
          if (link.readyState === WebSocket.OPEN) link.send(String(data));
          else queued.push(String(data));
        },
        async close(peer) {
          peer.data.link.close();
          if (closingStale) {
            await refresh();
            faults.offline = true;
          }
        },
      },
    });
    cleanup.push(() => proxy.stop(true));
    const url = `http://127.0.0.1:${proxy.port}`;
    const cloud = { bridge: true, machine: "desk", url, mirror: options.mirror, redact: options.redact };
    const process = new BrokerTarget("rust", {
      files: { "config/scp/cloud.json": JSON.stringify(cloud) },
      env: {
        SCP_TOKEN: token,
        SCP_TEST_HOOKS: "1",
        SCP_TEST_OBJ_GRANT_CLOCK: clockPath,
        ...(provider ? { SCP_OBJECTIVES_URL: provider.url, SCP_OBJECTIVES_SECRET_ENV: "SCP_TOKEN" } : {}),
      },
    });
    cleanup.push(() => process.dispose());
    return async () => {
      await process.start();
      const observer = await RelayClient.connect(process.socket);
      cleanup.push(() => observer.close());
      await observer.hello({ observe: true });
      const status = () => observer.request<{ connected: boolean; account: string | null }>("cloud_status", {});
      let last = await status();
      const connected = async () => {
        last = await status();
        return last.connected;
      };
      refresh = connected;
      await waitFor(connected, "native bridge ready");
      // The fixture's synchronous queue probes use the shared SQLite schema.
      const db = new Database(join(process.dir, "relay.db"));
      cleanup.push(() => db.close());
      db.run("PRAGMA busy_timeout = 2000");
      const probe = new RelayCore(
        { all: <T>(query: string, ...args: SqlValue[]) => db.query(query).all(...args) as T[] },
        { now: () => clock.now, hash: sha256Hex },
      );
      const key = `grant_maps:${JSON.stringify([url, "desk"])}`;
      const core = {
        objBridge: {
          get target() {
            return probe.objState(key);
          },
        },
        objState: probe.objState.bind(probe),
        objGrantDue: probe.objGrantDue.bind(probe),
        objGrantReconnect: probe.objGrantReconnect.bind(probe),
      };
      return { socket: process.socket, stop: () => process.stop(), bridge: { status: () => last }, connected, core };
    };
  }
  const startNative = native ? nativeTarget() : undefined;
  const start = async () => {
    if (startNative) return startNative();
    const broker = await startBroker({
      dir,
      policyPath: join(dir, "policy.json"),
      idleMs: 0,
      log: () => {},
      now: () => clock.now,
      objectivesRetryMs: 20,
      ...(provider ? { objectivesProvider: new HttpObjectivesProvider({ url: provider.url, secret: async () => token }) } : {}),
      bridge: {
        url: target.url,
        token,
        machine: "desk",
        mirror: options.mirror,
        redact: options.redact,
        webSocket: Link as unknown as BridgeConfig["webSocket"],
        backoff: { minMs: 10, maxMs: 20 },
      },
    });
    cleanup.push(() => broker.stop());
    await waitFor(() => broker.bridge?.status().connected, "bridge ready");
    return { ...broker, connected: () => broker.bridge?.status().connected };
  };
  let broker = await start();
  const connect = async (hello: Hello) => {
    const client = await RelayClient.connect(broker.socket);
    cleanup.push(() => client.close());
    const result = await client.hello(hello);
    return { client, ...result };
  };
  const { client: human } = await connect({ human: true, tty: true });
  const { client: lead } = await connect({ claim: { handle: "lead", harness: "codex" } });
  await human.request("obj_space_create", { slug: "work", key: "W", org: true });
  await human.request("obj_space_member", { space: "acme/work", principal: "acme/desk/lead", role: "member", tree: true });
  const item = await human.request<Item>("obj_create", { space: "acme/work", kind: "project", title: "work", agent: "acme/desk/lead" });
  const local = await human.request("obj_space_create", { slug: "work", key: "W" });
  expect(local).toMatchObject({ address: "local/work" });
  await human.request("obj_create", { space: "local/work", kind: "project", title: "local" });
  const spawn = async (objective: { item?: string; kind?: "issue" }, handle = "worker", parent = lead) => {
    const grant = await parent.grant({ name: handle, title: "private title", objective });
    const child = await connect({ claim: { grant: grant.token, handle, harness: "codex" } });
    expect(child.endpoint?.address).toBe(`local/${handle}`);
    return child;
  };
  const restart = async () => {
    await broker.stop();
    faults.offline = false;
    broker = await start();
  };
  const disconnect = async () => {
    faults.offline = true;
    socket.close();
    await waitFor(async () => !(await broker.connected()), "bridge down");
  };
  const reconnect = async () => {
    if (!faults.offline) await disconnect();
    faults.offline = false;
    await waitFor(broker.connected, "bridge reconnected");
  };
  const maps = () => requests.filter((r) => r.method === "bridge_grant_map").map((r) => r.params);
  return {
    get broker() {
      return broker;
    },
    human,
    lead,
    item,
    spawn,
    maps,
    requests,
    answers,
    faults,
    delayed,
    clock,
    restart,
    disconnect,
    reconnect,
    connect,
  };
}

const view = (client: RelayClient) => client.request<EndpointView>("whoami", {});
const mapped = (client: RelayClient) => waitFor(async () => (await view(client)).objective, "confirmed org objective", 3000);

const grantHubs = new Set(["ts", "hosted", "rust-sqlite", "rust-pg"]);
const hubs = targetNames.filter((name) => grantHubs.has(name));
const brokers = objBrokers?.split(",").map((name) => name.trim()) ?? selectedBrokerTargets ?? ["ts", "rust"];
const targets = hubs.flatMap((hub) => [...(brokers.includes("ts") ? [hub] : []), ...(brokerBinary && brokers.includes("rust") ? [`rust@${hub}`] : [])]);

describe.each(targets)("%s hub spawn grants", (name) => {
  if (!enabled(hubName(name))) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }

  test.each([false, true])(
    "a claim maps the hub worker despite a colliding local id (provider %s)",
    async (provider) => {
      const s = await setup(name, { provider, redact: true });
      const { client, endpoint } = await s.spawn({ item: s.item.address });
      expect(await mapped(client)).toEqual({ item: s.item.id, short_id: "W-1", address: "acme/work/W-1" });
      const hub = await client.request<Item>("obj_get", { item: s.item.address });
      expect(hub.agent).toBe(s.answers[0]!.result!.endpoint as string);
      expect(hub.agent).not.toBe(endpoint!.id);
      expect(await s.human.request("obj_get", { item: "W-1" })).toMatchObject({ agent: null, title: "local" });
      expect(s.maps()[0]).toMatchObject({ from: "lead", child: "worker", title: "worker" });
      expect(JSON.stringify(s.maps())).not.toContain("krt_");
      expect(Object.keys(s.maps()[0]!).sort()).toEqual(["binding", "child", "child_holder", "from", "from_holder", "objective", "op_id", "title"]);
      const next = await s.spawn({ kind: "issue" }, "sub", client);
      expect((await mapped(next.client)).short_id).toBe("W-2");
      expect(s.maps()[1]!.granter_item).toBe(s.item.id);
      await s.human.request("obj_update", { item: s.item.address, set: { agent: null } });
      s.clock.now += 55_000;
      await waitFor(async () => !(await view(client)).objective, "reassigned objective hidden");
    },
    15000,
  );

  test("only selected workers map, after the hub acknowledges their placement", async () => {
    const s = await setup(name, { mirror: ["kind:human", "ep:lead", "ep:worker"] });
    const excluded = await s.spawn({ item: s.item.address }, "excluded");
    s.faults.delay = true;
    const worker = await s.spawn({ item: s.item.address });
    await waitFor(() => s.delayed.length >= 2, "worker and grant mirrors", 3000);
    expect(s.maps()).toEqual([]);
    s.faults.delay = false;
    for (const deliver of s.delayed) deliver();
    expect((await mapped(worker.client)).item).toBe(s.item.id);
    expect((await view(excluded.client)).objective).toBeUndefined();
    expect(s.maps().map((p) => p.child)).toEqual(["worker"]);
    for (const r of s.requests.filter((r) => r.method === "mirror")) expect(JSON.stringify(r)).not.toContain("local/excluded");
  }, 15000);

  test("a temporarily unavailable hub and a broker restart keep the original spend", async () => {
    const s = await setup(name);
    s.faults.unavailable = true;
    const worker = await s.spawn({ item: s.item.address });
    await waitFor(() => s.maps().length, "first attempt", 2500);
    expect((await view(worker.client)).objective).toBeUndefined();
    s.faults.unavailable = false;
    await s.restart();
    const resumed = await s.connect({ resume: worker.token! });
    expect((await mapped(resumed.client)).item).toBe(s.item.id);
    expect(s.maps().length).toBeGreaterThan(1);
    expect(s.maps().at(-1)).toEqual(s.maps()[0]!);
  }, 15000);

  test("a confirmed binding can queue offline and must confirm the view again on every link", async () => {
    const s = await setup(name);
    await s.disconnect();
    const worker = await s.spawn({ item: s.item.address });
    expect(s.maps()).toHaveLength(0);
    await s.reconnect();
    expect((await mapped(worker.client)).item).toBe(s.item.id);
    await s.disconnect();
    expect((await view(worker.client)).objective).toBeUndefined();
    s.faults.hideReads = true;
    await s.reconnect();
    await waitFor(() => s.requests.filter((r) => r.params?.method === "obj_get" && r.params.from === "worker").length === 2, "fresh read");
    expect((await view(worker.client)).objective).toBeUndefined();
    s.faults.hideReads = false;
    s.clock.now += 1_000;
    expect((await mapped(worker.client)).item).toBe(s.item.id);
    expect(s.maps()).toHaveLength(1);
  }, 15000);

  test.each([false, true])(
    "an offline rename preserves the assignment and waits for placement (restart %s)",
    async (restart) => {
      const s = await setup(name);
      const worker = await s.spawn({ item: s.item.address });
      const objective = await mapped(worker.client);
      const agent = s.answers[0]!.result!.endpoint;
      await s.human.request("obj_space_member", { space: "acme/work", principal: "acme/desk/worker", role: "member" });
      await s.human.request("obj_space_member", { space: "acme/work", principal: "acme/desk/lead", role: "member", tree: false });
      await s.disconnect();
      await s.human.request("rename", { endpoint: "worker", handle: "renamed" });
      s.faults.delay = true;
      if (restart) await s.restart();
      else await s.reconnect();
      await waitFor(() => s.delayed.length, "placement acknowledgement");
      expect(s.requests.some((r) => r.params?.method === "obj_get" && r.params.from === "renamed")).toBe(false);
      expect(s.requests.filter((r) => r.method === "mirror").at(-1)!.params).toMatchObject({
        full: false,
        endpoints: [expect.objectContaining({ address: "local/lead" }), expect.objectContaining({ address: "local/renamed" })],
      });
      s.faults.delay = false;
      for (const deliver of s.delayed) deliver();
      const { client } = restart ? await s.connect({ resume: worker.token! }) : worker;
      expect(await mapped(client)).toEqual(objective);
      expect(await client.request("obj_get", { item: s.item.address })).toMatchObject({ agent });
      expect(s.maps()).toHaveLength(1);
    },
    15000,
  );

  test("a missing caller retries confirmation but a missing item clears it", async () => {
    const s = await setup(name);
    const worker = await s.spawn({ item: s.item.address });
    const objective = await mapped(worker.client);
    s.faults.missing = "no endpoint desk/worker";
    s.clock.now += 45_000;
    await waitFor(async () => !(await view(worker.client)).objective, "hidden during backoff");
    expect(s.broker.core.objGrantDue()).toEqual([]);
    s.faults.missing = "";
    s.clock.now += 1000;
    expect(await mapped(worker.client)).toEqual(objective);
    s.faults.missing = `no item ${objective.address}`;
    s.clock.now += 45_000;
    await waitFor(async () => !(await view(worker.client)).objective, "item gone");
    s.broker.core.objGrantReconnect();
    expect(s.broker.core.objGrantDue()).toEqual([]);
    expect(s.maps()).toHaveLength(1);
  }, 15000);

  test.each([false, true])(
    "a missing advertisement pauses queued grants until a binding returns (rebound %s)",
    async (rebound) => {
      const s = await setup(name);
      const target = s.broker.core.objBridge!.target!;
      const [key] = JSON.parse(target);
      const existing = await s.spawn({ item: s.item.address, kind: "issue" }, "existing");
      const objective = await mapped(existing.client);
      await s.disconnect();
      const worker = await s.spawn({ item: s.item.address });
      s.faults.old = true;
      await s.reconnect();
      expect((await view(existing.client)).objective).toBeUndefined();
      expect(s.broker.core.objState(key)).toBe(target);
      expect(s.broker.core.objGrantDue()).toHaveLength(2);
      const skipped = await s.spawn({ item: s.item.address }, "skipped");
      s.faults.old = false;
      s.faults.noObjectives = true;
      await s.reconnect();
      expect(s.broker.core.objGrantDue()).toHaveLength(2);
      expect(s.maps()).toHaveLength(1);
      s.faults.noObjectives = false;
      s.faults.rebound = rebound;
      await s.reconnect();
      if (rebound) {
        expect(s.broker.core.objGrantDue()).toEqual([]);
        s.faults.rebound = false;
        await s.reconnect();
        expect((await view(existing.client)).objective).toBeUndefined();
        expect((await view(worker.client)).objective).toBeUndefined();
        expect(s.maps()).toHaveLength(1);
      } else {
        expect(await mapped(existing.client)).toEqual(objective);
        expect((await mapped(worker.client)).item).toBe(s.item.id);
        expect(s.maps().map((p) => p.child)).toEqual(["existing", "worker"]);
      }
      expect((await view(skipped.client)).objective).toBeUndefined();
    },
    15000,
  );

  test("a socket replaced as hello resolves cannot change the account or binding", async () => {
    const s = await setup(name);
    const target = s.broker.core.objBridge!.target;
    await s.disconnect();
    s.faults.stale = true;
    s.faults.offline = false;
    await waitFor(() => s.faults.offline, "hello socket closed");
    expect(s.broker.bridge!.status().account).toBe("acme");
    expect(s.broker.core.objBridge!.target).toBe(target);
  }, 15000);

  test("the human issuing a grant under a lead acts as the member who bound the machine", async () => {
    const s = await setup(name);
    const { token } = await s.human.grant({ name: "worker", under: "lead", objective: { item: s.item.id } });
    const worker = await s.connect({ claim: { handle: "worker", harness: "codex", grant: token } });
    expect((await mapped(worker.client)).item).toBe(s.item.id);
    expect(s.maps()[0]!.from).toBe("");
    expect(s.maps()[0]).not.toHaveProperty("from_holder");
  }, 15000);

  test("losing the answer replays one child and a failed confirmation retries only the read", async () => {
    const s = await setup(name);
    s.faults.lose = true;
    s.faults.hideReads = true;
    const worker = await s.spawn({ item: s.item.address, kind: "issue" });
    await waitFor(() => s.requests.some((r) => r.params?.method === "obj_get" && r.params.from === "worker"), "confirmation", 3000);
    expect((await view(worker.client)).objective).toBeUndefined();
    s.faults.hideReads = false;
    s.clock.now += 1000;
    expect((await mapped(worker.client)).short_id).toBe("W-2");
    expect(s.maps()).toHaveLength(2);
    expect(s.maps()[1]).toEqual(s.maps()[0]!);
    expect(s.answers[1]!.result).toEqual(s.answers[0]!.result!);
    const list = await s.human.request<{ items: Item[] }>("obj_items", { space: "acme/work" });
    expect(list.items).toHaveLength(2);
    expect(list.items.find((i) => i.short_id === "W-2")).toMatchObject({ title: "private title" });
  }, 15000);

  test("an old hub gets no grant call and a later advertisement covers only new grants", async () => {
    const s = await setup(name, { old: true });
    const worker = await s.spawn({ item: s.item.address });
    s.faults.old = false;
    await s.reconnect();
    expect((await view(worker.client)).objective).toBeUndefined();
    expect(await s.human.request("obj_get", { item: s.item.address })).toMatchObject({ agent: s.item.agent });
    expect(s.maps()).toHaveLength(0);
    const fresh = await s.spawn({ item: s.item.address }, "fresh");
    expect((await mapped(fresh.client)).item).toBe(s.item.id);
    expect(s.maps()).toHaveLength(1);
  }, 15000);

  test("a lead without edit rights can still spawn and the hub answers null", async () => {
    const s = await setup(name);
    await s.human.request("obj_space_member", { space: "acme/work", principal: "acme/desk/lead", role: "guest", tree: true });
    const worker = await s.spawn({ item: s.item.address });
    await waitFor(() => s.answers.length, "mapping refusal", 2500);
    expect(s.answers[0]!.result).toEqual({ mapping: null });
    expect((await view(worker.client)).objective).toBeUndefined();
    expect(await s.human.request("obj_get", { item: s.item.address })).toMatchObject({ agent: s.item.agent });
  }, 15000);
});
