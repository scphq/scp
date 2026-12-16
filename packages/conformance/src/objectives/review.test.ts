import { expect, setDefaultTimeout, test } from "bun:test";
import { accessSync, constants } from "node:fs";
import { objNativeReview } from "../../../cli/src/test-setup";
import { brokerTargetEnabled } from "../broker/target";
import { resetViolations, violations } from "../broker/wire";
import { brokerBinary } from "../environment";
import { opt, refused, registerBrokerReviewHistory, registerSingleReview, required } from "./review-single";
import { connectTarget, targets } from "./targets";

setDefaultTimeout(30_000);

if (!targets.length) throw new Error("SCP_OBJ_TARGETS selected no review cases");
if (objNativeReview !== undefined) {
  if (objNativeReview !== "required" && objNativeReview !== "absent") throw new Error("SCP_OBJ_NATIVE_REVIEW must be required or absent");
  const plain = targets.includes("broker:rust");
  const turso = targets.includes("broker:rust-turso");
  if ((!plain && !turso) || (objNativeReview === "required" && turso))
    throw new Error(`Wrong native review targets for ${objNativeReview}: ${targets.join(", ")}`);
}

const selections = targets.map((target) => {
  const [kind, engine = "ts", extra] = target.split(":");
  const native = kind === "broker" && (engine === "rust" || engine === "rust-turso");
  if (kind === "broker") {
    if (extra !== undefined || !["ts", "ts-node", "ts-native", "rust", "rust-turso"].includes(engine))
      throw new Error(`Invalid broker review target: ${target}`);
    if (native) {
      if (!brokerBinary) throw new Error(`SCP_BROKER_BIN is required for ${engine}`);
      accessSync(brokerBinary, constants.X_OK);
    } else if (!brokerTargetEnabled(engine)) throw new Error(`Missing broker binary for ${engine}`);
  }
  return { target, kind, engine, native };
});

const offers = new Map<string, string[]>();
for (const { target, kind, engine, native } of selections) {
  if (kind === "broker-provider" && !brokerTargetEnabled(engine)) continue;
  resetViolations();
  const probe = await connectTarget(target);
  const capabilities = probe.parts;
  await probe.close();
  if (violations.length) throw new Error(`Invalid review probe for ${target}: ${violations.join("\n")}`);
  if (kind === "broker") {
    const enabled = !native || (engine === "rust" && objNativeReview !== "absent");
    if (
      !capabilities.includes("objectives") ||
      !capabilities.includes("objectives.wake") ||
      capabilities.includes("objectives.reviews") !== enabled ||
      (native && capabilities.includes("objectives.reviews.org"))
    )
      throw new Error(`Unexpected review offer from ${engine}: ${capabilities.join(", ")}`);
  }
  offers.set(target, capabilities);
}

for (const { target, kind, engine, native } of selections) {
  const capabilities = offers.get(target);
  if (!capabilities) {
    test.skip(`independent review [${target}] requires the selected broker engine`);
    continue;
  }
  if (kind === "broker" && (engine === "ts" || engine === "ts-node"))
    test(`[${target}] advertises independent review`, () => {
      expect(capabilities).toContain("objectives.reviews");
    });
  const serves = capabilities.includes("objectives.reviews");
  if (kind === "broker") registerBrokerReviewHistory(target, engine, serves);
  if (!serves) {
    test(`[${target}] without objectives.reviews rejects its methods and options`, async () => {
      resetViolations();
      const { raw, client, close, parts } = await connectTarget(target, native);
      try {
        await refused(raw("obj_spaces", opt), "invalid_params");
        const tag = crypto.randomUUID().slice(0, 8);
        const { id } = await client.spaceCreate({ slug: `plain-${tag}`, key: `P${tag.toUpperCase()}` });
        const item = native ? await client.create({ space: id, kind: "issue", title: "Ordinary" }) : undefined;
        for (const method of ["obj_reviews", "obj_review_request", "obj_review_decide"])
          await refused(raw(method, item ? { item: item.id } : {}), "method_not_found");
        await refused(raw("obj_items", { space: id, filter: "review:requested" }), "invalid_params");
        await refused(raw("obj_space_update", { space: id, set: { settings: { review: required } }, reason: "Unsupported policy" }), "invalid_params");
        if (item) {
          expect(parts).toContain("objectives");
          expect(parts).toContain("objectives.wake");
          expect(parts).not.toContain("objectives.reviews");
          expect(parts).not.toContain("objectives.reviews.org");
          await refused(raw("obj_get", { item: item.id, reviews: false }), "invalid_params");
          await refused(raw("obj_items", { space: id, filter: "review:approved" }), "invalid_params");
          expect((await client.update(item.id, { state: "done" })).state_category).toBe("completed");
        }
      } finally {
        await close();
        expect(violations.splice(0)).toEqual([]);
      }
    });
    continue;
  }
  registerSingleReview(target, () => connectTarget(target, true));
}
