import { OrgHub as Hub } from "../../src/hub/object";

export { default } from "../../src/index";

/** the org hub, answering the objectives routes the way obj-core's hub will: it echoes the caller, and the hub of a `nohub` caller has none yet */
export class OrgHub extends Hub {
  override async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    if (url.pathname.startsWith("/obj/")) {
      const caller = JSON.parse(request.headers.get("x-scp-obj-caller") ?? "null") as { name?: string } | null;
      if (caller?.name?.startsWith("nohub")) return new Response("not found", { status: 404 });
      const body = request.method === "POST" ? await request.json() : null;
      return Response.json({ route: url.pathname, caller, body, org: request.headers.get("x-scp-hub-org") });
    }
    return super.fetch(request);
  }
}
