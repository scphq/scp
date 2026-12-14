import { afterAll, describe, expect, test } from "bun:test";
import { hostedConformance, objReviewRequire, objReviewTargets, selectedTargets } from "../environment";
import { ProcessTarget } from "../targets";
import { reviewCases } from "./review-cases";
import { marker, ReviewWorld } from "./review-world";

const part = "objectives.reviews";
for (const name of new Set(objReviewTargets ?? ["in-process"])) {
  if (["bridge", "provider", "provider-url", "rust", "rust-sqlite", "rust-pg", "docker"].includes(name)) {
    console.warn(`[${name}] skipping multi-principal review: not in this release`);
    test.skip(`[${name}] not in this release`);
    continue;
  }
  if (name !== "in-process" && name !== "hub" && name !== "hosted") throw new Error(`Unknown review target ${name}`);
  const relay = name === "hub" ? "ts" : name;
  if ((name === "hosted" && !hostedConformance) || (name !== "in-process" && selectedTargets && !selectedTargets.includes(relay))) {
    const reason = name === "hosted" && !hostedConformance ? "SCP_CONFORMANCE_HOSTED=1" : `SCP_CONFORMANCE_TARGETS=${relay}`;
    test.skipIf(!objReviewRequire)(`[${name}] requires ${reason}`, () => {
      throw new Error(`Set ${reason}`);
    });
    continue;
  }
  const target = name === "in-process" ? undefined : new ProcessTarget(relay);
  const world = (personal = false) => new ReviewWorld(name, target, personal);
  const probe = world();
  let advertised: string[];
  let bootstrap: string[] | undefined;
  try {
    await target?.start({}, {}, [], { SCP_TEST_HOOKS: "1", SCP_TEST_HOST_WRITE_FAILS: marker });
    const { parts, boot } = await probe.probe();
    advertised = parts;
    bootstrap = boot;
  } catch (error) {
    await target?.stop();
    throw error;
  } finally {
    await probe.close();
  }
  describe(`multi-principal review [${name}]`, () => {
    afterAll(async () => {
      await target?.stop();
    });
    const serves = advertised.includes(part);
    if (!serves) console.warn(`[${name}] skipping multi-principal review: objectives.reviews not advertised`);
    test("hello and available bootstrap advertise consistent capabilities", () => {
      expect(advertised).toContain("objectives");
      if (bootstrap) expect(bootstrap.includes(part)).toBe(serves);
      if (serves) expect(advertised).toContain("objectives.wake");
    });
    if (objReviewRequire)
      test("the selected hub advertises objectives.reviews", () => {
        expect(advertised).toContain(part);
        if (bootstrap) expect(bootstrap).toContain(part);
      });
    for (const scenario of reviewCases) {
      const reason = !serves ? "objectives.reviews not advertised" : scenario.skip?.(name);
      if (reason) {
        test.skip(`${scenario.name} (${reason})`);
        continue;
      }
      test(scenario.name, async () => {
        const fixture = world();
        try {
          await scenario.run(fixture, world);
        } finally {
          await fixture.close();
        }
      }, 45000);
    }
  });
}
