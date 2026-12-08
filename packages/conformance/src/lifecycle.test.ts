import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import type { EndpointView } from "@scp-dev/core";
import { ensureBuilt, Machine } from "./machines";
import { delivered, scenario, view } from "./scenarios";
import { enabled, ProcessTarget, targetNames, waitFor } from "./targets";

type Row = { address: string; historic?: true; [key: string]: unknown };
const tree = (root: string, child: string) => [view(root), view(child, { tree: root, parent_ep: root, depth: 1 })];
const ago = (ms: number) => new Date(Date.now() - ms).toISOString();

describe.each(targetNames)("%s default reach conformance", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  test("through the hub an agent reaches its own tree and every root, never another tree's child", async () => {
    await scenario(name, async ({ bridge }) => {
      const alpha = await bridge("acme", "alpha", tree("ra", "ka"));
      const beta = await bridge("acme", "beta", tree("rb", "kb"));
      const sent = await alpha.result<{ id: string }>("forward", { from: "ka", params: { to: "beta/rb", body: "to the other root" } });
      expect((await delivered(beta, sent.id)).endpoint).toBe("beta/rb");
      const refused = async (from: string, to: string) => (await alpha.call("forward", { from, params: { to, body: "x" } })).error?.data.code;
      expect(await refused("ka", "beta/kb")).toBe("not_found");
      expect(await refused("ra", "beta/kb")).toBe("not_found");
      const back = await beta.result<{ id: string }>("forward", { from: "kb", params: { to: "alpha/ra", body: "to the first root" } });
      expect((await delivered(alpha, back.id)).endpoint).toBe("alpha/ra");
    });
  }, 30000);
});

describe.each(targetNames)("%s default reach across bridged brokers", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  const target = new ProcessTarget(name);
  const machines: Machine[] = [];
  beforeAll(async () => {
    ensureBuilt();
    await target.start();
    const { token } = await target.mint("acme", "ada", { device: true });
    machines.push(new Machine("laptop", target, token), new Machine("desk", target, token));
    await Promise.all(machines.map((machine) => machine.start()));
  }, 60000);
  afterAll(async () => {
    await Promise.allSettled(machines.map((machine) => machine.stop()));
    await target.stop();
  });
  test("a child's list through the hub shows the other machine's root but not its child", async () => {
    const [laptop, desk] = machines as [Machine, Machine];
    await laptop.child(await laptop.claim("lroot"), "lkid");
    const dkid = await desk.child(await desk.claim("droot"), "dkid");
    const list = async () => (await dkid.request<{ endpoints: EndpointView[] }>("list", { all: true })).endpoints.map((e) => e.address);
    await waitFor(async () => (await desk.list()).some((e) => e.address === "acme/laptop/lkid"), "laptop/lkid mirrored to desk");
    const seen = await list();
    expect(seen).toContain("acme/laptop/lroot");
    expect(seen).toContain("local/droot");
    expect(seen).not.toContain("acme/laptop/lkid");
    expect((await dkid.request<{ deliveries: object[] }>("send", { to: "laptop/lroot", body: "hello root" })).deliveries).toHaveLength(1);
    await expect(dkid.request("send", { to: "laptop/lkid", body: "hello child" })).rejects.toMatchObject({ code: "not_found" });
  }, 60000);
});

describe.each(targetNames)("%s historic conformance", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  test("an agent idle past historicAfterS leaves the hub list and the graph until asked for, and a message to it brings it back", async () => {
    await scenario(
      name,
      async ({ target, bridge }) => {
        const idle = ago(10 * 60_000);
        const alpha = await bridge("acme", "alpha", [view("sleeper", { presence: "offline", last_seen: idle, active_at: idle })]);
        const beta = await bridge("acme", "beta", [view("caller")]);
        const { token } = await target.mint("acme", "owner");
        const listed = async (params: object = {}) => (await alpha.result<{ endpoints: Row[] }>("list", params)).endpoints;
        const graphs = name !== "hosted";
        const dashboard = async (query = "") => {
          const response = await fetch(`${target.url}/v1/dashboard/graph${query}`, { headers: { authorization: `Bearer ${token}` } });
          expect(response.status).toBe(200);
          return ((await response.json()) as { nodes: Row[] }).nodes;
        };
        const sleeper = (rows: Row[]) => rows.find((row) => row.address === "acme/alpha/sleeper");
        await Bun.sleep(1100);
        if (graphs) expect(sleeper(await dashboard())).toBeUndefined();
        expect(sleeper(await listed())).toBeUndefined();
        if (graphs) {
          expect(sleeper(await dashboard("?historic=1"))).toMatchObject({ historic: true });
          expect(sleeper(await dashboard("?historic=true"))).toMatchObject({ historic: true });
        }
        expect(sleeper(await listed({ historic: true }))).toMatchObject({ historic: true });
        expect(sleeper(await listed({ all: true }))).toMatchObject({ historic: true });
        await beta.result("forward", { from: "caller", params: { to: "alpha/sleeper", body: "wake up" } });
        const back = await waitFor(async () => sleeper(await (graphs ? dashboard() : listed())), "the sleeper back in the graph", 900);
        expect(back.historic).toBeUndefined();
      },
      { historicAfterS: 1 },
    );
  }, 30000);

  test("a mirrored agent's activity is its mirrored active_at, not a fresher last_seen nor its bridge closing", async () => {
    await scenario(
      name,
      async ({ bridge }) => {
        const idle = ago(10 * 60_000);
        const alpha = await bridge("acme", "alpha", [
          view("idler", { presence: "idle", last_seen: ago(1000), active_at: idle }),
          view("worker", { presence: "online", last_seen: idle, active_at: idle }),
        ]);
        const beta = await bridge("acme", "beta", [view("caller")]);
        const listed = async (params: object = {}) =>
          (await beta.result<{ endpoints: Row[] }>("list", params)).endpoints.filter((row) => row.address.startsWith("acme/alpha/"));
        const historic = (rows: Row[]) =>
          rows
            .filter((row) => row.historic)
            .map((row) => row.address.split("/").pop())
            .sort();
        expect(await listed()).toEqual([]);
        expect(historic(await listed({ historic: true }))).toEqual(["idler", "worker"]);
        await alpha.close();
        await waitFor(async () => (await listed({ all: true })).every((row) => row.presence === "offline"), "alpha's rows offline");
        expect(await listed()).toEqual([]);
        expect(historic(await listed({ historic: true }))).toEqual(["idler", "worker"]);
      },
      { historicAfterS: 60 },
    );
  }, 30000);

  test("a mirror that leaves out active_at falls back to its last_seen, and a future active_at stops at the hub's clock", async () => {
    await scenario(
      name,
      async ({ bridge }) => {
        const alpha = await bridge("acme", "alpha", [
          view("napper", { presence: "idle", last_seen: ago(10 * 60_000), active_at: ago(10 * 60_000) }),
          view("ahead", { presence: "idle", last_seen: ago(10 * 60_000), active_at: new Date(Date.now() + 86_400_000).toISOString() }),
        ]);
        const listed = async () => (await alpha.result<{ endpoints: Row[] }>("list", { all: true })).endpoints;
        const row = (rows: Row[], handle: string) => rows.find((r) => r.address === `acme/alpha/${handle}`)!;
        expect(row(await listed(), "napper").historic).toBe(true);
        expect(Date.parse(row(await listed(), "ahead").active_at as string)).toBeLessThanOrEqual(Date.now());
        await alpha.result("mirror", { endpoints: [view("napper", { presence: "idle", last_seen: new Date().toISOString() })], full: false });
        expect(row(await listed(), "napper").historic).toBeUndefined();
        await Bun.sleep(2100);
        expect(row(await listed(), "ahead").historic).toBe(true);
      },
      { historicAfterS: 2 },
    );
  }, 30000);
});
