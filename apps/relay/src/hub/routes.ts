import type { ActivityRow, EndpointView, TopicBoardRow } from "@scp-dev/core";
import type { HoldView, HubGraph, MachineRow } from "@scp-dev/hub";
import { authenticate } from "../credentials";
import type { Env } from "../env";
import { type IdentifiedGraph, identify, orgIdentities } from "../identity";
import { foreignPage, json } from "../util";
import { DASH_BINDING_HEADER, DASH_HEADER, GRANT_HEADER, hubGrant, ORG_HEADER } from "./grant";
import { JUDGE_HEADER } from "./judge";

export const INTERNAL = "https://hub.internal";

export const hubStub = (env: Env, orgId: string): DurableObjectStub => env.HUB.get(env.HUB.idFromName(`hub:${orgId}`));

/**
 * `/v1/relay/ws` and `/v1/relay/rpc`: refuses a page of another site, so a credential a proxy adds for the browser cannot act for
 * it, then authenticates the bearer and hands the request to its org's hub with the grant
 */
export async function hubRoute(req: Request, env: Env, path: "ws" | "rpc"): Promise<Response> {
  if (foreignPage(req, env)) return json({ error: "bad_origin", message: "This request came from another site." }, 403);
  const auth = await authenticate(env.DB, req.headers.get("authorization"));
  if (!auth.ok) return json({ error: auth.reason === "missing" ? "unauthorized" : auth.reason, message: "The bearer credential is not valid." }, 401);
  if (path === "ws" && req.headers.get("upgrade")?.toLowerCase() !== "websocket")
    return json({ error: "upgrade_required", message: "The hub is a WebSocket." }, 426);
  if (path === "rpc" && req.method !== "POST") return json({ error: "method_not_allowed", message: "POST a JSON-RPC request." }, 405);
  const headers = new Headers();
  for (const [name, value] of req.headers) if (!name.startsWith("x-scp-") && name !== "authorization" && name !== "cookie") headers.set(name, value);
  headers.set(GRANT_HEADER, JSON.stringify(hubGrant(auth.grant, Date.now())));
  headers.set(ORG_HEADER, auth.grant.org);
  headers.set(JUDGE_HEADER, (await judgeEnabled(env.DB, auth.grant.orgId)) ? "1" : "0");
  const stub = hubStub(env, auth.grant.orgId);
  if (path === "ws") return stub.fetch(`${INTERNAL}/ws`, { headers });
  return stub.fetch(`${INTERNAL}/rpc`, { method: "POST", headers, body: await req.arrayBuffer() });
}

/** closes the hub sockets of a revoked credential or of a member who left; best effort, revalidation is the backstop */
export async function closeGrants(env: Env, orgId: string, match: { tokenId: string } | { actorId: string }): Promise<void> {
  try {
    const res = await hubStub(env, orgId).fetch(`${INTERNAL}/grant/revoke`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(match),
    });
    await res.body?.cancel();
  } catch (e) {
    console.error("scp-relay hub revoke failed", e);
  }
}

export interface Overview {
  machines: MachineRow[];
  endpoints: EndpointView[];
  activity: ActivityRow[];
}

/** the org hub's machines, endpoints and latest activity for the dashboard; null when the hub does not answer */
export async function hubOverview(env: Env, orgId: string): Promise<Overview | null> {
  try {
    const res = await hubStub(env, orgId).fetch(`${INTERNAL}/overview`);
    if (!res.ok) {
      await res.body?.cancel();
      return null;
    }
    return (await res.json()) as Overview;
  } catch (e) {
    console.error("scp-relay hub overview failed", e);
    return null;
  }
}

/** the org hub's topics for the dashboard; null when the hub does not answer */
export async function hubTopics(env: Env, orgId: string): Promise<TopicBoardRow[] | null> {
  try {
    const res = await hubStub(env, orgId).fetch(`${INTERNAL}/topics`);
    if (!res.ok) {
      await res.body?.cancel();
      return null;
    }
    return ((await res.json()) as { topics: TopicBoardRow[] }).topics;
  } catch (e) {
    console.error("scp-relay hub topics failed", e);
    return null;
  }
}

/** the org hub's live graph: endpoints, spawn edges and message counts over the last `minutes`, no bodies, each machine with its member's identity; null when the hub does not answer */
export async function hubGraph(env: Env, orgId: string, minutes?: number): Promise<IdentifiedGraph | null> {
  try {
    const res = await hubStub(env, orgId).fetch(`${INTERNAL}/graph${minutes === undefined ? "" : `?minutes=${minutes}`}`);
    if (!res.ok) {
      await res.body?.cancel();
      return null;
    }
    const [g, who] = await Promise.all([res.json() as Promise<HubGraph>, orgIdentities(env.DB, orgId)]);
    return identify(g, who);
  } catch (e) {
    console.error("scp-relay hub graph failed", e);
    return null;
  }
}

/** what a dashboard stream ends with: the sign-in session (its hash) or the credential (its id), and when it expires */
export interface DashBinding {
  session?: string;
  token?: string;
  expires: number;
}

/** a member's read-only event stream from the org hub: presence, endpoint and message metadata, never a body */
export function hubEvents(env: Env, orgId: string, userId: string, binding: DashBinding, obj?: { caller: string; org: string }): Promise<Response> {
  return hubStub(env, orgId).fetch(`${INTERNAL}/dash${obj ? "?obj=1" : ""}`, {
    headers: {
      upgrade: "websocket",
      [DASH_HEADER]: userId,
      [DASH_BINDING_HEADER]: JSON.stringify(binding),
      ...(obj ? { "x-scp-obj-caller": obj.caller, [ORG_HEADER]: obj.org } : {}),
    },
  });
}

/** closes the dashboard streams a signed-out session opened, in every org of its user; best effort, expiry is the backstop */
export async function closeSessionStreams(env: Env, userId: string, session: string): Promise<void> {
  const orgs = await env.DB.prepare("SELECT org_id FROM memberships WHERE user_id = ?").bind(userId).all<{ org_id: string }>();
  await Promise.all(
    orgs.results.map(async ({ org_id }) => {
      try {
        const res = await hubStub(env, org_id).fetch(`${INTERNAL}/dash/close`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ session }),
        });
        await res.body?.cancel();
      } catch (e) {
        console.error("scp-relay dashboard close failed", e);
      }
    }),
  );
}

/** whether the org's owner turned the relay judge on; off when the column is missing too */
export async function judgeEnabled(db: D1Database, orgId: string): Promise<boolean> {
  try {
    const row = await db.prepare("SELECT judge_enabled FROM orgs WHERE id = ?").bind(orgId).first<{ judge_enabled: number | null }>();
    return row?.judge_enabled === 1;
  } catch {
    return false;
  }
}

/** tells the org's hub the flag at once; best effort, the next hub request carries it too */
export async function hubJudge(env: Env, orgId: string, enabled: boolean): Promise<void> {
  try {
    const res = await hubStub(env, orgId).fetch(`${INTERNAL}/judge`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ enabled }),
    });
    await res.body?.cancel();
  } catch (e) {
    console.error("scp-relay hub judge toggle failed", e);
  }
}

/** the org hub's open holds, without bodies; null when the hub does not answer */
export async function hubHolds(env: Env, orgId: string, state: "held" | "releasing" = "held"): Promise<HoldView[] | null> {
  try {
    const res = await hubStub(env, orgId).fetch(`${INTERNAL}/holds?state=${state}`);
    if (!res.ok) {
      await res.body?.cancel();
      return null;
    }
    return ((await res.json()) as { holds: HoldView[] }).holds;
  } catch (e) {
    console.error("scp-relay hub holds failed", e);
    return null;
  }
}

/** releases or refuses a held message; the hub's message when it refused the action */
export async function hubHold(
  env: Env,
  orgId: string,
  action: "release" | "refuse",
  body: { id: string; by: string; reason?: string },
): Promise<{ ok: true } | { ok: false; status: number; message: string }> {
  const res = await hubStub(env, orgId).fetch(`${INTERNAL}/holds/${action}`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  if (res.ok) {
    await res.body?.cancel();
    return { ok: true };
  }
  const failed = (await res.json().catch(() => null)) as { message?: string } | null;
  return { ok: false, status: res.status, message: failed?.message ?? "The hub refused that." };
}
