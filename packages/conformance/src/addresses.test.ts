import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { delivered, forward, scenarioOn, view } from "./scenarios";
import { enabled, ProcessTarget, targetNames } from "./targets";

describe.each(targetNames)("%s local address conformance", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  const target = new ProcessTarget(name);
  beforeAll(() => target.start(), name === "rust-pg" || name === "docker" ? 90000 : 20000);
  afterAll(() => target.stop());

  let nextAccount = 0;
  const freshAccount = () => `acme-${++nextAccount}`;

  test("an account handle that reads as the local user part is never created", async () => {
    for (const reserved of ["local", "me"]) await expect(target.mint(reserved, "owner")).rejects.toThrow();
    expect((await target.mint(freshAccount(), "owner")).token).toBeString();
  });

  test("a bridge mirrors and forwards from local/ and me/ views alike", async () => {
    await scenarioOn(target, async ({ bridge }) => {
      const account = freshAccount();
      const alpha = await bridge(account, "alpha", [view("source"), { ...view("legacy"), address: "me/legacy" }]);
      const beta = await bridge(account, "beta", [view("impl")]);
      const peers = await beta.result<{ endpoints: { address: string }[] }>("list", {});
      expect(peers.endpoints.map((e) => e.address)).toEqual(expect.arrayContaining([`${account}/alpha/source`, `${account}/alpha/legacy`]));
      for (const from of ["source", "legacy"]) {
        const sent = await forward(alpha, "beta/impl", {}, from);
        expect((await delivered(beta, sent.id)).message.from.address).toBe(`${account}/alpha/${from}`);
      }
    });
  });

  test("a topic segment names no endpoint", async () => {
    await scenarioOn(target, async ({ bridge }) => {
      const account = freshAccount();
      const alpha = await bridge(account, "alpha", [view("source")]);
      await bridge(account, "beta", [view("impl")]);
      for (const to of ["beta/#news", `${account}/#news`, `${account}/beta/#news`]) await expect(forward(alpha, to)).rejects.toThrow();
    });
  });
});
