import { describe, expect, test } from "bun:test";
import { ROLLOUT_CLOSE } from "@scp-dev/core";
import { scenario } from "./scenarios";
import { enabled, targetNames, waitFor } from "./targets";

const status = async (url: string) => {
  const response = await fetch(`${url}/v1/rollout`);
  expect(response.status).toBe(200);
  expect(response.headers.get("cache-control")).toBe("public, max-age=5");
  return (await response.json()) as { id: string; state: string; poll_s: number; jitter_s: number; wait_s: number };
};

describe.each(targetNames)("%s rolling updates conformance", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  test.skipIf(name === "hosted")("a graceful restart tells every bridge to wait, closes it with 4012, and comes back done under a new id", async () => {
    await scenario(name, async ({ target, bridge }) => {
      const before = await status(target.url);
      expect(before.state).toBe("done");
      const wire = await bridge("acme", "alpha");
      expect(wire.closeCode).toBeUndefined();

      await target.restart();
      await waitFor(() => wire.closeCode !== undefined, "the bridge closed");
      expect(wire.closeCode).toBe(ROLLOUT_CLOSE);
      const [notice] = wire.notifications("rollout");
      expect(notice).toMatchObject({ id: before.id });
      expect(notice!.jitter_s as number).toBeGreaterThanOrEqual(5);
      expect(wire.notifications("rollout")).toHaveLength(1);

      const after = await status(target.url);
      expect(after.state).toBe("done");
      expect(after.id).not.toBe(before.id);
      const again = await bridge("acme", "alpha");
      expect(again.closeCode).toBeUndefined();
    });
  });

  const options = name === "hosted" ? { timeout: 30000 } : {};
  test("past bridgeHandshakes bridges on their first mirror, a bridge hello is turned away with the notice and 4012", options, async () => {
    await scenario(
      name,
      async ({ connect, bridge }) => {
        await bridge("acme", "alpha");
        const pending = await connect();
        await pending.hello({ machine: "beta", bridge: true });
        const refused = await connect();
        const answer = refused.call("hello", { protocol: "scp/1", machine: "gamma", bridge: true });
        await waitFor(() => refused.closeCode !== undefined, "the refused bridge closed");
        expect(refused.closeCode).toBe(ROLLOUT_CLOSE);
        expect(refused.notifications("rollout")[0]).toMatchObject({ poll_s: 5 });
        void answer.catch(() => {});

        await pending.result("mirror", { endpoints: [], full: true });
        const admitted = await connect();
        expect(await admitted.hello({ machine: "gamma", bridge: true })).toMatchObject({ machine: "gamma" });
      },
      { bridgeHandshakes: 1 },
    );
  });
});
