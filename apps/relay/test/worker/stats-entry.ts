import { OrgHub as Hub } from "../../src/hub/object";

export { default } from "../../src/index";

/** the org hub, but the hub of `brokenco` throws on a stats call and that of `slowco` answers only after the Worker gave up */
export class OrgHub extends Hub {
  override async fetch(request: Request): Promise<Response> {
    if (new URL(request.url).pathname === "/stats") {
      const org = await this.ctx.storage.get<string>("hub:org");
      if (org === "brokenco") throw new Error("the hub broke");
      if (org === "slowco") await new Promise((resolve) => setTimeout(resolve, 8_000));
    }
    return super.fetch(request);
  }
}
