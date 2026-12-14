import { OrgHub as Hub } from "../../src/hub/object";

export { default } from "../../src/index";

/** Older RPCs merge unknown settings. Exercise a destructive legacy replacement separately. */
export class OrgHub extends Hub {
  override async alarm(): Promise<void> {
    // Let the expiry probe send its request before revalidation runs.
    if (this.ctx.getWebSockets().some((ws) => ws.deserializeAttachment()?.machine === "expiry")) return;
    await super.alarm();
  }

  override async fetch(request: Request): Promise<Response> {
    const path = new URL(request.url).pathname;
    if (path === "/test/alarm") {
      await super.alarm();
      return new Response(null, { status: 204 });
    }
    if (path !== "/test/drop-review") return super.fetch(request);
    try {
      this.ctx.storage.transactionSync(() => {
        this.ctx.storage.sql.exec("UPDATE obj_spaces SET seq = seq + 1 WHERE slug = 'p'");
        this.ctx.storage.sql.exec("UPDATE obj_spaces SET settings = '{}' WHERE slug = 'p'");
      });
      return Response.json({ result: {} });
    } catch (e) {
      return Response.json({ error: { message: String(e), data: { code: "sqlite_abort" } } });
    }
  }
}
