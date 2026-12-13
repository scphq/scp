import { OrgHub as Hub } from "../../src/hub/object";

export { default } from "../../src/index";

/** Older RPCs merge unknown settings. Exercise a destructive legacy replacement separately. */
export class OrgHub extends Hub {
  override async fetch(request: Request): Promise<Response> {
    if (new URL(request.url).pathname !== "/test/drop-review") return super.fetch(request);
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
