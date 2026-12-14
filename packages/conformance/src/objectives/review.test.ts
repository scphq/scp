import { expect, setDefaultTimeout, test } from "bun:test";
import { objNativeReview } from "../../../cli/src/test-setup";
import { brokerTargetEnabled } from "../broker/target";
import { violations } from "../broker/wire";
import { opt, refused, registerSingleReview, required } from "./review-single";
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

for (const target of targets) {
  const [kind, engine = "ts"] = target.split(":");
  if ((kind === "broker" || kind === "broker-provider") && !brokerTargetEnabled(engine)) {
    if (kind === "broker") throw new Error(`Missing broker binary for ${engine}`);
    test.skip(`independent review [${target}] requires the selected broker engine`);
    continue;
  }
  const probe = await connectTarget(target);
  const supported = probe.parts.includes("objectives.reviews");
  await probe.close();
  const native = kind === "broker" && (engine === "rust" || engine === "rust-turso");
  if (native) {
    const enabled = engine === "rust" && objNativeReview !== "absent";
    if (supported !== enabled || probe.parts.includes("objectives.reviews.org"))
      throw new Error(`Unexpected review offer from ${engine}: ${probe.parts.join(", ")}`);
  }
  if (kind === "broker" && (engine === "ts" || engine === "ts-node"))
    test(`[${target}] advertises independent review`, () => {
      expect(probe.parts).toContain("objectives.reviews");
    });
  if (!supported) {
    test(`[${target}] without objectives.reviews rejects its methods and options`, async () => {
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
        if (native) expect(violations.splice(0)).toEqual([]);
      }
    });
    continue;
  }
  registerSingleReview(target, () => connectTarget(target, true));
}
