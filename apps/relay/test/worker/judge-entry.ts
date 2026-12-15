import { OrgHub as Hub } from "../../src/hub/object";

export { default } from "../../src/index";

export class OrgHub extends Hub {
  override async fetch(request: Request): Promise<Response> {
    if (request.method !== "POST" || new URL(request.url).pathname !== "/test/unconfirmed") return super.fetch(request);
    const row = this.ctx.storage.sql
      .exec<{ expires_at: number }>(
        "UPDATE judge_holds SET state = 'releasing', claim = NULL WHERE id = ? AND state = 'held' RETURNING expires_at",
        await request.text(),
      )
      .one();
    return new Response(new Date(row.expires_at).toISOString());
  }
}
