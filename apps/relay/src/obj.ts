import { APP_FILE, shell } from "../../objectives/scripts/shell";
import { authenticate } from "./credentials";
import type { Env, User } from "./env";
import { ORG_HEADER } from "./hub/grant";
import { hubStub, INTERNAL } from "./hub/routes";
import { requireMember } from "./orgs";
import { HttpError, json } from "./util";
import { type Ctx, checkCsrf, checkOrigin, loadCtx } from "./web";

/** the header the org hub reads the caller of an objectives call from */
export const OBJ_CALLER_HEADER = "x-scp-obj-caller";

/** the member an objectives call runs as (CONTRACT section 10): `mb_<id>`, with the org role; a scoped credential only reads */
export interface ObjCaller {
  member: string;
  name: string;
  role: "owner" | "admin" | "member";
  scoped: boolean;
}

const RPC_BODY_MAX = 2 * 1024 * 1024;

/** a signed-in member as the hub's objectives see them */
export function memberCaller(user: User, role: ObjCaller["role"]): ObjCaller {
  return { member: `mb_${user.id}`, name: user.email, role, scoped: false };
}

/** the body, refused as soon as it passes `max` bytes rather than after it is all in memory */
async function readLimited(req: Request, max: number): Promise<ArrayBuffer> {
  const declared = Number(req.headers.get("content-length") ?? "0");
  const tooLarge = () => new HttpError(413, "too_large", "The batch is too large.");
  if (declared > max) throw tooLarge();
  const reader = req.body?.getReader();
  if (!reader) return new ArrayBuffer(0);
  const parts: Uint8Array[] = [];
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    size += value.byteLength;
    if (size > max) {
      await reader.cancel();
      throw tooLarge();
    }
    parts.push(value);
  }
  const out = new Uint8Array(size);
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.byteLength;
  }
  return out.buffer;
}

/** a signed-in browser for `?org=`, or a device credential for its own org */
async function caller(req: Request, env: Env, url: URL): Promise<{ orgId: string; handle: string; caller: ObjCaller }> {
  const header = req.headers.get("authorization");
  let user: User;
  let handle = url.searchParams.get("org") ?? "";
  if (header !== null) {
    const auth = await authenticate(env.DB, header);
    if (!auth.ok) throw new HttpError(401, auth.reason === "missing" ? "unauthorized" : auth.reason, "The bearer credential is not valid.");
    if (auth.grant.kind === "token") throw new HttpError(403, "forbidden", "API tokens join the hub; objectives take a browser session or a device login.");
    if (handle && handle !== auth.grant.org) throw new HttpError(404, "not_found", "No such organization.");
    handle = auth.grant.org;
    user = { id: auth.grant.userId, email: auth.grant.email };
  } else {
    const ctx: Ctx = await loadCtx(req, env);
    if (!ctx.user) throw new HttpError(401, "signed_out", "Your session ended. Sign in again.");
    if (req.method !== "GET" && req.method !== "HEAD") {
      checkOrigin(ctx);
      checkCsrf(ctx, req.headers.get("x-csrf-token"));
    }
    user = ctx.user;
  }
  if (!handle) throw new HttpError(400, "invalid_params", "Name the org with ?org=.");
  const m = await requireMember(env.DB, handle, user.id);
  return { orgId: m.org.id, handle: m.org.handle, caller: memberCaller(user, m.role) };
}

/** `GET /v1/obj/bootstrap` and `POST /v1/obj/rpc`: authenticated here, answered by the org's hub */
export async function objApi(req: Request, env: Env, url: URL): Promise<Response> {
  const route = url.pathname.slice("/v1/obj/".length);
  if (!(route === "bootstrap" && req.method === "GET") && !(route === "rpc" && req.method === "POST")) throw new HttpError(404, "not_found", "Not found.");
  if (route === "rpc" && !(req.headers.get("content-type") ?? "").toLowerCase().startsWith("application/json"))
    throw new HttpError(415, "bad_content_type", "POST a JSON-RPC body.");
  const { orgId, handle, caller: who } = await caller(req, env, url);
  const headers = { [OBJ_CALLER_HEADER]: JSON.stringify(who), [ORG_HEADER]: handle, "content-type": "application/json" };
  const body = route === "rpc" ? await readLimited(req, RPC_BODY_MAX) : undefined;
  const res = await hubStub(env, orgId).fetch(`${INTERNAL}/obj/${route}`, { method: req.method, headers, ...(body ? { body } : {}) });
  if (res.status === 404) {
    await res.body?.cancel();
    return json({ error: "unavailable", message: "This hub does not serve objectives yet." }, 503);
  }
  return new Response(res.body, {
    status: res.status,
    headers: { "content-type": "application/json; charset=utf-8", "cache-control": "no-store", "x-content-type-options": "nosniff" },
  });
}

/** `/orgs/<handle>/objectives/...`: the app's shell for a member; its assets come from the ASSETS binding */
export async function objPage(ctx: Ctx, user: User, handle: string): Promise<Response> {
  await requireMember(ctx.env.DB, handle, user.id);
  if (!ctx.env.ASSETS) throw new HttpError(503, "unavailable", "The objectives app is not deployed on this relay.");
  const manifest = await ctx.env.ASSETS.fetch(new URL("/manifest.json", ctx.url));
  if (!manifest.ok) throw new HttpError(503, "unavailable", "The objectives app is not deployed on this relay.");
  const files = (await manifest.json()) as { js: string; css: string };
  const base = `/orgs/${handle}`;
  const html = shell({
    files,
    assets: "/objectives",
    base: `${base}/objectives`,
    events: `${base}/events`,
    csrf: ctx.csrf,
    org: handle,
    signIn: "/sign-in",
  });
  return new Response(html, {
    headers: {
      "content-type": "text/html; charset=utf-8",
      "cache-control": "no-store",
      "x-content-type-options": "nosniff",
      "referrer-policy": "same-origin",
      "x-frame-options": "DENY",
      "content-security-policy":
        "default-src 'none'; style-src 'self' https://fonts.googleapis.com; font-src https://fonts.gstatic.com; script-src 'self'; connect-src 'self'; img-src 'self' data:; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
    },
  });
}

/** `/objectives/<file>`: the built app's content-hashed files, from the Worker's static assets, cached for good */
export async function objAsset(req: Request, env: Env, url: URL): Promise<Response> {
  const file = url.pathname.startsWith("/objectives/") ? url.pathname.slice("/objectives/".length) : "";
  if (!APP_FILE.test(file) || !env.ASSETS) throw new HttpError(404, "not_found", "Not found.");
  const res = await env.ASSETS.fetch(new Request(new URL(`/${file}`, url), { method: "GET", headers: req.headers }));
  const out = new Response(res.body, res);
  out.headers.set("cache-control", res.ok ? "public, max-age=31536000, immutable" : "no-store");
  out.headers.set("x-content-type-options", "nosniff");
  return out;
}
