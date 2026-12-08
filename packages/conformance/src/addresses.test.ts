import { describe, expect, test } from "bun:test";
import { delivered, forward, scenario, view } from "./scenarios";
import { enabled, targetNames } from "./targets";

describe.each(targetNames)("%s local address conformance", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }

  test("an account handle that reads as the local user part is never created", async () => {
    await scenario(name, async ({ target }) => {
      for (const reserved of ["local", "me"]) await expect(target.mint(reserved, "owner")).rejects.toThrow();
      expect((await target.mint("acme", "owner")).token).toBeString();
    });
  });

  test("a bridge mirrors and forwards from local/ and me/ views alike", async () => {
    await scenario(name, async ({ bridge }) => {
      const alpha = await bridge("acme", "alpha", [view("source"), { ...view("legacy"), address: "me/legacy" }]);
      const beta = await bridge("acme", "beta", [view("impl")]);
      const peers = await beta.result<{ endpoints: { address: string }[] }>("list", {});
      expect(peers.endpoints.map((e) => e.address)).toEqual(expect.arrayContaining(["acme/alpha/source", "acme/alpha/legacy"]));
      for (const from of ["source", "legacy"]) {
        const sent = await forward(alpha, "beta/impl", {}, from);
        expect((await delivered(beta, sent.id)).message.from.address).toBe(`acme/alpha/${from}`);
      }
    });
  });

  test("a topic segment names no endpoint", async () => {
    await scenario(name, async ({ bridge }) => {
      const alpha = await bridge("acme", "alpha", [view("source")]);
      await bridge("acme", "beta", [view("impl")]);
      for (const to of ["beta/#news", "acme/#news", "acme/beta/#news"]) await expect(forward(alpha, to)).rejects.toThrow();
    });
  });
});
