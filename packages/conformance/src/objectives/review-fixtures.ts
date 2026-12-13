import type { Database } from "bun:sqlite";
import { applyReviewSeed, type ReviewFixture } from "./review-seed";

export type { ReviewFixture } from "./review-seed";

export function seedReviewFixture(db: Database, fixture: ReviewFixture) {
  const changes = applyReviewSeed(
    fixture,
    (sql, ...params) => db.query(sql).run(...params).changes,
    (write) => db.transaction(write)(),
  );
  return { changes };
}
