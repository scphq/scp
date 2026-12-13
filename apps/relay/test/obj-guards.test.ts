import { expect, test } from "bun:test";
import { join } from "node:path";
import { startRelay } from "./harness";
import { reviewObject, reviewPolicy, seedReviewMembers } from "./review-fixture";

test("Durable Object SQLite enforces hub review guards and rolls back transactionSync", async () => {
  const relay = await startRelay({ entry: join(import.meta.dir, "worker/obj-guards-entry.ts") });
  try {
    await seedReviewMembers(relay.mf);
    const { hub, rpc } = await reviewObject(relay.mf);
    expect(await rpc("obj_space_create", { slug: "work", key: "W", access: "org_write", settings: { review: reviewPolicy } })).toHaveProperty("result");
    const item = (await rpc("obj_create", { space: "work", kind: "issue", title: "Work" })).result!.id;
    const check = await hub.fetch("https://hub.internal/test/guards");
    const { json, guards, attempts } = (await check.json()) as {
      json: unknown[];
      guards: { name: string }[];
      attempts: { error: string; before: unknown; after: unknown }[];
    };
    expect(json).toEqual([
      { valid: 1, mode: "required", type: "object" },
      { valid: 0, mode: expect.stringMatching(/malformed JSON/i), type: expect.stringMatching(/malformed JSON/i) },
    ]);
    expect(guards.map((g) => g.name)).toEqual(["obj_review_guard_v1_done", "obj_review_guard_v1_insert", "obj_review_guard_v1_settings"]);
    expect(attempts).toHaveLength(3);
    for (const { error, before, after } of attempts) {
      expect(error).toContain("review required: this store needs an engine with review support");
      expect(after).toEqual(before);
    }
    const approve = async () => {
      const { version, material, latest_id } = (await rpc("obj_reviews", { item })).result!;
      const { review } = (await rpc("obj_review_request", { item, reviewer: "mb_n", if_version: version, if_material: material, if_review: latest_id }))
        .result!;
      expect((await rpc("obj_review_decide", { item, review: review.id, decision: "approved" }, "n")).result?.review.state).toBe("approved");
    };
    const close = () => rpc("obj_update", { item, set: { state: "done" } });
    await approve();
    const db = await relay.mf.getD1Database("DB");
    await db.prepare("UPDATE memberships SET created_at = 3 WHERE org_id = 'org' AND user_id = 'n'").run();
    expect((await close()).error?.data.code).toBe("scope_refused");
    expect((await rpc("obj_reviews", { item })).result).toMatchObject({ reviews: [{ state: "dismissed", dismissal: "ineligible" }] });
    await approve();
    expect((await close()).result?.state).toBe("done");
  } finally {
    await relay.dispose();
  }
}, 30_000);
