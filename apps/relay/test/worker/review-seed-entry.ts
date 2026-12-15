import { applyReviewSeed, parseReviewSeed, reviewSeedUrl } from "../../../../packages/conformance/src/objectives/review-seed";
import { OrgHub as Hub } from "../../src/hub/object";

export { default } from "../../src/index";

export class OrgHub extends Hub {
  override async fetch(request: Request): Promise<Response> {
    if (request.method !== "POST" || request.url !== reviewSeedUrl || this.env.SCP_TEST_HOOKS !== "1") return super.fetch(request);
    const fixture = parseReviewSeed(await request.json().catch(() => null));
    if (!fixture) return Response.json({ error: "invalid" }, { status: 400 });
    const { storage } = this.ctx;
    try {
      const changes = applyReviewSeed(
        fixture,
        (sql, ...params) => storage.sql.exec(sql, ...params).rowsWritten,
        (write) => storage.transactionSync(write),
      );
      return changes ? Response.json({ ok: true }) : Response.json({ error: "missing fixture" }, { status: 404 });
    } catch {
      return Response.json({ error: "seed failed", kind: fixture.kind }, { status: 500 });
    }
  }
}
