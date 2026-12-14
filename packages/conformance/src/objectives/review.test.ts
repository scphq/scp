import { expect, setDefaultTimeout, test } from "bun:test";
import { brokerTargetEnabled } from "../broker/target";
import { opt, refused, registerSingleReview, required } from "./review-single";
import { connectTarget, targets } from "./targets";

setDefaultTimeout(30_000);

for (const target of targets) {
  const [kind, engine = "ts"] = target.split(":");
  if ((kind === "broker" || kind === "broker-provider") && !brokerTargetEnabled(engine)) {
    test.skip(`independent review [${target}] requires the selected broker engine`);
    continue;
  }
  const probe = await connectTarget(target);
  const supported = probe.parts.includes("objectives.reviews");
  await probe.close();
  if (kind === "broker" && (engine === "ts" || engine === "ts-node"))
    test(`[${target}] advertises independent review`, () => {
      expect(probe.parts).toContain("objectives.reviews");
    });
  if (!supported) {
    test(`[${target}] without objectives.reviews rejects its methods and options`, async () => {
      const { raw, client, close } = await connectTarget(target);
      try {
        for (const method of ["obj_reviews", "obj_review_request", "obj_review_decide"]) await refused(raw(method, {}), "method_not_found");
        await refused(raw("obj_spaces", opt), "invalid_params");
        const tag = crypto.randomUUID().slice(0, 8);
        const { id } = await client.spaceCreate({ slug: `plain-${tag}`, key: `P${tag.toUpperCase()}` });
        await refused(raw("obj_items", { space: id, filter: "review:requested" }), "invalid_params");
        await refused(raw("obj_space_update", { space: id, set: { settings: { review: required } }, reason: "Unsupported policy" }), "invalid_params");
      } finally {
        await close();
      }
    });
    continue;
  }
  registerSingleReview(target, () => connectTarget(target, true));
}
