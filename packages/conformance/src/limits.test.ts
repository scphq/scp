import { describe, expect, test } from "bun:test";
import { scenario, view } from "./scenarios";
import { enabled, targetNames, waitFor } from "./targets";

describe.each(targetNames)("%s hub limits conformance", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  const options = name === "hosted" ? { timeout: 30000 } : {};
  test("socket capacity returns HTTP 429 too_many_sockets and frees after close", options, async () => {
    await scenario(
      name,
      async ({ target, connect }) => {
        const first = await connect();
        await first.hello({ observe: true });
        const token = (await target.mint("acme", "owner", { device: true })).token;
        const response = await fetch(`${target.url}/v1/relay/ws`, {
          headers: {
            authorization: `Bearer ${token}`,
            upgrade: "websocket",
            connection: "Upgrade",
            "sec-websocket-key": "dGhlIHNhbXBsZSBub25jZQ==",
            "sec-websocket-version": "13",
          },
        });
        expect(response.status).toBe(429);
        expect(await response.json()).toMatchObject({ error: "too_many_sockets" });
        await first.close();
        const next = await connect();
        expect(await next.hello({ observe: true })).toMatchObject({ limits: { sockets: 1 } });
      },
      { sockets: 1 },
    );
  });
  test("machine capacity refuses a new binding with too_large", options, async () => {
    await scenario(
      name,
      async ({ bridge, connect }) => {
        await bridge("acme", "alpha");
        const second = await connect();
        expect((await second.call("hello", { protocol: "scp/1", machine: "beta", bridge: true })).error?.data.code).toBe("too_large");
        const observer = await connect();
        await observer.hello({ observe: true });
        expect(await observer.result("machines")).toMatchObject({ machines: [expect.objectContaining({ name: "alpha" })] });
      },
      { machines: 1 },
    );
  });
  test("endpoint capacity refuses a mirror beyond the cap", options, async () => {
    await scenario(
      name,
      async ({ bridge }) => {
        const wire = await bridge("acme", "alpha", [view("first")]);
        const refused = (await wire.call("mirror", { endpoints: [view("second"), view("third")], full: false })).error;
        expect(refused?.data.code).toBe("too_large");
        expect(refused?.message).toMatch(/^at most 2 endpoints on this relay, and this needs \d+; the deployment raises the endpoints key of SCP_LIMITS$/);
      },
      { endpoints: 2 },
    );
  });
  test("callsPerMinute refuses excess client calls with a positive retry_after", options, async () => {
    await scenario(
      name,
      async ({ connect }) => {
        const wire = await connect();
        await wire.hello({ observe: true });
        await wire.result("list");
        const excess = await wire.call("list");
        expect(excess.error?.data.code).toBe("rate_limited");
        expect(excess.error?.data.retry_after).toBeGreaterThan(0);
      },
      { callsPerMinute: 2 },
    );
  });
  test("Infinity disables machine and endpoint caps and is null in hello", options, async () => {
    await scenario(
      name,
      async ({ bridge, connect }) => {
        const wire = await connect();
        expect(await wire.hello({ observe: true })).toMatchObject({ limits: { machines: null, endpoints: null } });
        await bridge("acme", "alpha", [view("first"), view("second"), view("third")]);
        const second = await bridge("acme", "beta", [view("fourth")]);
        expect((await second.result<{ endpoints: object[] }>("list", { all: true })).endpoints.length).toBeGreaterThanOrEqual(4);
        const observer = await wire.result<{ machines: object[] }>("machines");
        expect(observer.machines).toHaveLength(2);
      },
      { machines: Infinity, endpoints: Infinity },
    );
  });
  test("a configured frame limit closes a larger WebSocket frame with 1009 and answers a larger HTTP request too_large", options, async () => {
    await scenario(
      name,
      async ({ target, connect }) => {
        const wire = await connect();
        expect(await wire.hello({ observe: true })).toMatchObject({ limits: { frameBytes: 4096 } });
        const { token } = await target.mint("acme", "owner", { device: true });
        const response = await fetch(`${target.url}/v1/relay/rpc`, {
          method: "POST",
          headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
          body: JSON.stringify({ id: 1, method: "hello", params: { padding: "x".repeat(4097) } }),
        });
        expect(await response.json()).toMatchObject({ id: null, error: { code: -32000, data: { code: "too_large" } } });
        wire.ws.send("x".repeat(4097));
        expect(await waitFor(() => wire.closeCode, "oversized frame close")).toBe(1009);
      },
      { frameBytes: 4096 },
    );
  });
  test("a sync part refused by the endpoint cap leaves its sync intact, so the last part still sweeps", options, async () => {
    await scenario(
      name,
      async ({ bridge }) => {
        const a = await bridge("acme", "alpha", [view("omitted"), view("first"), view("second")]);
        const b = await bridge("acme", "beta");
        const sync = (part: number) => ({ id: "capped", part, parts: 2 });
        await a.result("mirror", { endpoints: [view("first")], full: true, sync: sync(1) });
        expect((await a.call("mirror", { endpoints: [view("first"), view("extra")], full: true, sync: sync(1) })).error?.data.code).toBe("too_large");
        await a.result("mirror", { endpoints: [view("second")], full: true, sync: sync(2) });
        const rows = (await b.result<{ endpoints: { address: string; presence: string }[] }>("list", { all: true })).endpoints;
        expect(rows.find((row) => row.address === "acme/alpha/omitted")?.presence).toBe("offline");
      },
      { endpoints: 4 },
    );
  });
  test("an unknown limit is ignored and a zero or null duration keeps its default", options, async () => {
    await scenario(
      name,
      async ({ connect }) => {
        const { limits } = (await (await connect()).hello({ observe: true })) as { limits: Record<string, unknown> };
        expect(limits).toMatchObject({ httpWaitS: 25, revalidateMs: 300000, refusalsPerMinute: 3 });
        expect(limits).not.toHaveProperty("futureLimitS");
      },
      { futureLimitS: 5, httpWaitS: 0, revalidateMs: 0, refusalsPerMinute: 3 },
    );
  });
  test("a lifted frame limit is reported as the hub enforces it: null takes a frame above 16 MiB, a number closes a larger one with 1009", async () => {
    await scenario(
      name,
      async ({ connect }) => {
        const wire = await connect();
        const { limits } = (await wire.hello({ observe: true })) as { limits: { frameBytes: number | null } };
        expect(limits.frameBytes).toBe(name === "ts" || name === "hosted" ? null : 16 << 20);
        if (limits.frameBytes === null) {
          expect((await wire.call("machines", { padding: "x".repeat((16 << 20) + 1) })).result).toBeDefined();
          expect(wire.closeCode).toBeUndefined();
          return;
        }
        expect((await wire.call("machines", { padding: "x".repeat(limits.frameBytes - 1024) })).result).toBeDefined();
        wire.ws.send("x".repeat(limits.frameBytes + 1));
        expect(await waitFor(() => wire.closeCode, "oversized frame close")).toBe(1009);
      },
      { frameBytes: Infinity },
    );
  }, 30000);
});
