import { afterAll, describe, expect, test } from "bun:test";
import { brokerTargetEnabled, brokerTargetNames, nativeBrokerTarget } from "../broker/target";
import { hostedConformance, machineBrokers, objReviewRequire, objReviewTargets, selectedTargets } from "../environment";
import { ProcessTarget, enabled, targetNames } from "../targets";
import { bridgeWorld, checkRoute, openSingle, registerRouteFaults, suffix } from "./review-bridge";
import { registerSingleReview } from "./review-single";
import { reviewCases } from "./review-cases";
import { marker, ReviewWorld } from "./review-world";

const part = "objectives.reviews";
const selection = new Set(objReviewTargets ?? ["in-process"]);
if (objReviewRequire && ![...selection].some((name) => ["in-process", "hub", "hosted", "bridge"].includes(name))) {
  test("requires an executable review family", () => {
    throw new Error("No supported review target selected");
  });
}
for (const name of selection) {
  if (name === "bridge") {
    await registerBridge();
    continue;
  }
  if (["provider", "provider-url", "rust", "rust-sqlite", "rust-pg", "docker"].includes(name)) {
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

function bridgeTargets() {
  const ts = brokerTargetNames.some((name) => name === "ts" && brokerTargetEnabled(name) && !nativeBrokerTarget(name));
  if (!ts || (machineBrokers && machineBrokers !== "ts")) return [];
  return targetNames.filter((name) => (name === "ts" || name === "hosted") && enabled(name));
}

async function registerBridge() {
  const names = bridgeTargets();
  if (!names.length || (selectedTargets?.includes("hosted") && !hostedConformance)) {
    const reason =
      selectedTargets?.includes("hosted") && !hostedConformance
        ? "hosted requires SCP_CONFORMANCE_HOSTED=1"
        : "requires SCP_BROKER_TARGETS=ts and a ts or hosted relay, without native or mixed machines";
    if (!objReviewRequire) console.warn(`[bridge] skipping multi-principal review: ${reason}`);
    test.skipIf(!objReviewRequire)(`[bridge] ${reason}`, () => {
      throw new Error(reason);
    });
  }
  for (const name of names) {
    const label = `bridge/ts/${name}`;
    const target = new ProcessTarget(name);
    try {
      await target.start({}, {}, [], { SCP_TEST_HOOKS: "1", SCP_TEST_HOST_WRITE_FAILS: marker });
      const { world } = bridgeWorld(target);
      const { parts, brokerParts, boot } = await world.probe().finally(() => world.close());
      const serves = checkRoute(parts, brokerParts!, boot);
      describe.serial(`multi-principal review [${label}]`, () => {
        afterAll(() => target.stop());
        test("hello and available bootstrap advertise consistent capabilities", () => {
          expect(checkRoute(parts, brokerParts!, boot)).toBe(serves);
          if (name === "hosted") expect(boot).toBeDefined();
          if (objReviewRequire) expect(brokerParts).toContain(suffix);
        });
        registerRouteFaults(target, serves);
        if (!serves) {
          console.warn(`[${label}] skipping positive scenarios: missing ${suffix}`);
          test.skip(`S and P families require ${suffix}`);
          return;
        }
        const ids = registerSingleReview(label, () => openSingle(target));
        const registered: string[] = [];
        for (const scenario of reviewCases) {
          if (scenario.skip?.("bridge")) continue;
          registered.push(scenario.name);
          const note =
            scenario.bridge === "personal"
              ? " [personal fixture]"
              : name === "hosted" && scenario.name.startsWith("P14 ")
                ? " [foreign principals without contact allowlist]"
                : "";
          test(scenario.name + note, async () => {
            const fixture = bridgeWorld(target);
            let primary = fixture.pool;
            try {
              await scenario.run(fixture.world, (personal) => {
                const other = bridgeWorld(target, personal);
                if (personal) primary = other.pool;
                return other.world;
              });
              primary.assertForwarded();
            } finally {
              await fixture.world.close();
            }
          }, 45000);
        }
        test("registers every single and multi-principal review variant", () => {
          expect(ids).toEqual(["S01", "S02", "S03", "S04", "S05", "S06", "S07", "S08", "S09", "S10", "S11", "S12", "S13"]);
          const principal = registered.filter((name) => /^P\d+ /.test(name));
          expect(principal).toHaveLength(39);
          expect([...new Set(principal.map((name) => name.split(" ", 1)[0]))]).toEqual([
            "P1",
            "P2",
            "P3",
            "P4",
            "P5",
            "P6",
            "P7",
            "P8",
            "P9",
            "P10",
            "P11",
            "P12",
            "P13",
            "P14",
            "P15",
            "P16",
          ]);
          expect(registered.filter((name) => !principal.includes(name))).toEqual([
            "Approval pins material, is consumed once and stays used after reopen",
            "Replacement, idempotency and newest-first history with reauthorization",
            "Peer queue precedes owner decisions, binds paging and uses exact me",
            "Concurrent requests and versioned closes each have one winner",
            "Hand-back pins the default after release and replays once",
            "Hand-back keeps an excluded-default notice and replays once",
            "Send-back skips revoked delivery and chooses the first eligible started state",
            "B3 split readers on one bridge get separate relations, notes and events",
            "Host write rollback leaves no round, verdict, wake, consumption or publication",
          ]);
          expect(registered.filter((name) => /^P(4|5|8|12|15|16) /.test(name))).toEqual([
            "P4 same binder on two machines survives rename, release and rebind",
            "P4 replacing the binding of a current worker excludes both controllers",
            "P5 an independent root decides without edit, close, claim or wake rights",
            "P5 a direct claim acts only for its own controller",
            "P8 independent human admins can review another member's worker",
            "P8 disjoint tree authority from reviewer excludes both slots",
            "P8 disjoint tree authority from worker excludes both slots",
            "P8 group authority over a legacy worker excludes the admin in both slots",
            ...["incarnation", "agent incarnation", "role", "placement", "authority", "retirement", "contributor", "binding"].map(
              (cause) => `P12 ${cause} dismisses pending and approved rounds once`,
            ),
            "P15 one human gets a warning and cannot self-complete",
            "P16 partial, cyclic and truncated placement never establishes a root",
            "P16 independent approvals survive revocation and same-member rebinding",
            "P16 a revoked mirror retains its binder across restart",
            "P16 older unused and used approvals survive a missing machine",
            "P16 a direct claimant survives leave and restart for contributions only",
            "P16 bridge adoption retains the offline direct claimant",
            "P16 machine reuse alone cannot transfer a direct claim",
            "P16 a purged creator and last agent leave their controller excluded",
            "P16 a departed owner stays excluded after rejoining",
            "P16 an incoming local agent without proof blocks approval",
            "P16 first successful review seeds legacy holders and retains prior ids",
            "P15 personal account binds mb_0 and warns before requiring review",
          ]);
        });
      });
    } catch (error) {
      await target.stop();
      throw error;
    }
  }
}
