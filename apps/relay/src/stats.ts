import { type HubStats, isoWeek, STATS_WEEKS_MAX, statsWeeks, WEEK_MS, weekOf, weekStart } from "@scp-dev/hub";
import type { Env } from "./env";
import { hubStub } from "./hub/routes";
import { HttpError, json, safeEqual } from "./util";

const DEFAULT_WEEKS = 6;
/** org hubs asked at once, and how long one may take */
const CONCURRENCY = 4;
const HUB_TIMEOUT_MS = 5_000;
/** the most org hubs one request asks; the orgs past it are listed without hub numbers and the response says so */
const MAX_HUBS = 500;
const WEEK_SQL = `(created_at - ${weekStart(0)}) / ${WEEK_MS}`;

type OrgHubStats = HubStats & { judge: boolean };

interface OrgRow {
  id: string;
  handle: string;
  created_at: number;
  members: number;
  devices: number;
  api_tokens: number;
  last_device_use: number | null;
}

const day = (ms: number | null): string | null => (ms === null ? null : new Date(ms).toISOString().slice(0, 10));
const iso = (ms: number | null): string | null => (ms === null ? null : new Date(ms).toISOString());

/** the bearer check of `/v1/admin/*`: not found without the secret, 401 without a bearer, 403 with a wrong one */
export function operator(req: Request, env: Env): void {
  const secret = env.ROLLOUT_SECRET;
  if (!secret) throw new HttpError(404, "not_found", "Not found.");
  const header = req.headers.get("authorization") ?? "";
  if (!header.startsWith("Bearer ")) throw new HttpError(401, "unauthorized", "Send the operator secret as a bearer.");
  if (!safeEqual(header.slice(7), secret)) throw new HttpError(403, "forbidden", "The operator secret is not valid.");
}

function weeksParam(url: URL): number {
  const raw = url.searchParams.get("weeks");
  if (raw === null) return DEFAULT_WEEKS;
  const n = Number(raw);
  if (!/^\d+$/.test(raw) || n < 1 || n > STATS_WEEKS_MAX) throw new HttpError(400, "invalid_request", `weeks is a whole number from 1 to ${STATS_WEEKS_MAX}.`);
  return n;
}

/** one org hub's numbers, or why there are none; never the hub's own error text */
async function orgHub(env: Env, orgId: string, since: number): Promise<OrgHubStats | { error: string }> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const timeout = new Promise<{ error: string }>((resolve) => {
    timer = setTimeout(() => resolve({ error: "timeout" }), HUB_TIMEOUT_MS);
  });
  const ask = (async (): Promise<OrgHubStats | { error: string }> => {
    try {
      const res = await hubStub(env, orgId).fetch(`https://hub.internal/stats?since=${since}`);
      if (!res.ok) {
        await res.body?.cancel();
        return { error: `hub answered ${res.status}` };
      }
      return (await res.json()) as OrgHubStats;
    } catch (e) {
      console.error("scp-relay hub stats failed", orgId, e);
      return { error: "hub unreachable" };
    }
  })();
  try {
    return await Promise.race([ask, timeout]);
  } finally {
    if (timer !== undefined) clearTimeout(timer);
  }
}

/** runs `fn` over `items`, at most `limit` at a time, keeping their order */
async function pooled<T, R>(items: T[], limit: number, fn: (item: T) => Promise<R>): Promise<R[]> {
  const out = new Array<R>(items.length);
  let next = 0;
  const worker = async () => {
    for (let i = next++; i < items.length; i = next++) out[i] = await fn(items[i]!);
  };
  await Promise.all(Array.from({ length: Math.min(limit, items.length) }, worker));
  return out;
}

const counts = (rows: { week: number; n: number }[]): Map<number, number> => new Map(rows.map((r) => [r.week, r.n]));

/**
 * `GET /v1/admin/stats?weeks=N` with the deployment's ROLLOUT_SECRET: counts across every org, from D1 and from each org's hub, by ISO
 * week. Counts and org handles only: no message, subject, address, email, name or secret
 */
export async function adminStats(req: Request, env: Env, url: URL): Promise<Response> {
  operator(req, env);
  if (req.method !== "GET") throw new HttpError(405, "method_not_allowed", "GET the stats.");
  const weeks = weeksParam(url);
  const now = Date.now();
  const since = weekStart(weekOf(now) - weeks + 1);
  const live = "revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?1)";
  const [totals, newOrgs, newUsers, newDevices, orgRows] = await env.DB.batch([
    env.DB.prepare(
      `SELECT (SELECT COUNT(*) FROM orgs) AS orgs, (SELECT COUNT(*) FROM users) AS users, (SELECT COUNT(*) FROM memberships) AS memberships,
        (SELECT COUNT(*) FROM device_credentials WHERE ${live}) AS devices_live,
        (SELECT COUNT(*) FROM device_credentials WHERE revoked_at IS NOT NULL) AS devices_revoked,
        (SELECT COUNT(*) FROM device_credentials WHERE revoked_at IS NULL AND expires_at <= ?1) AS devices_expired,
        (SELECT COUNT(*) FROM api_tokens WHERE ${live}) AS api_tokens_live,
        (SELECT COUNT(*) FROM api_tokens WHERE revoked_at IS NOT NULL) AS api_tokens_revoked`,
    ).bind(now),
    env.DB.prepare(`SELECT ${WEEK_SQL} AS week, COUNT(*) AS n FROM orgs WHERE created_at >= ? GROUP BY week`).bind(since),
    env.DB.prepare(`SELECT ${WEEK_SQL} AS week, COUNT(*) AS n FROM users WHERE created_at >= ? GROUP BY week`).bind(since),
    env.DB.prepare(`SELECT ${WEEK_SQL} AS week, COUNT(*) AS n FROM device_credentials WHERE created_at >= ? GROUP BY week`).bind(since),
    env.DB.prepare(
      `SELECT o.id, o.handle, o.created_at,
        (SELECT COUNT(*) FROM memberships m WHERE m.org_id = o.id) AS members,
        (SELECT COUNT(*) FROM device_credentials d WHERE d.org_id = o.id AND ${live}) AS devices,
        (SELECT COUNT(*) FROM api_tokens t WHERE t.org_id = o.id AND ${live}) AS api_tokens,
        (SELECT MAX(d.last_used_at) FROM device_credentials d WHERE d.org_id = o.id) AS last_device_use
       FROM orgs o ORDER BY o.created_at, o.id`,
    ).bind(now),
  ]);
  const t = totals!.results[0] as Record<string, number>;
  const orgs = orgRows!.results as unknown as OrgRow[];
  const asked = orgs.slice(0, MAX_HUBS);
  const hubs = await pooled(asked, CONCURRENCY, (org) => orgHub(env, org.id, since));

  const hub = {
    endpoints: 0,
    agents: 0,
    machines: 0,
    bridges: 0,
    messages: 0,
    local_messages: 0,
    deliveries_pending: 0,
    active_1d: 0,
    active_7d: 0,
    active_42d: 0,
    holds_held: 0,
    judged_orgs: 0,
    errors: 0,
  };
  const weekly = statsWeeks(since, now).map((w) => ({ week: w.week, start: w.start, orgs: 0, users: 0, devices: 0, messages: 0, local_messages: 0 }));
  const byWeek = new Map(weekly.map((w) => [w.start, w]));
  for (const h of hubs) {
    if ("error" in h) {
      hub.errors++;
      continue;
    }
    hub.endpoints += h.endpoints.total;
    hub.agents += h.endpoints.agent;
    hub.machines += h.machines.total;
    hub.bridges += h.machines.bridges;
    hub.messages += h.messages.total;
    hub.local_messages += h.messages.local;
    hub.deliveries_pending += h.deliveries.pending;
    hub.active_1d += h.active.d1;
    hub.active_7d += h.active.d7;
    hub.active_42d += h.active.d42;
    hub.holds_held += h.holds?.held ?? 0;
    if (h.judge) hub.judged_orgs++;
    for (const w of h.messages.weekly) {
      const into = byWeek.get(w.start);
      if (!into) continue;
      into.messages += w.messages;
      into.local_messages += w.local;
    }
  }
  const added = { orgs: counts(newOrgs!.results as never), users: counts(newUsers!.results as never), devices: counts(newDevices!.results as never) };
  for (const w of weekly) {
    const week = weekOf(Date.parse(w.start));
    w.orgs = added.orgs.get(week) ?? 0;
    w.users = added.users.get(week) ?? 0;
    w.devices = added.devices.get(week) ?? 0;
  }

  return json({
    generated_at: new Date(now).toISOString(),
    weeks,
    since: day(since),
    totals: {
      orgs: t.orgs,
      users: t.users,
      memberships: t.memberships,
      devices: { live: t.devices_live, revoked: t.devices_revoked, expired: t.devices_expired },
      api_tokens: { live: t.api_tokens_live, revoked: t.api_tokens_revoked },
      hub,
    },
    weekly,
    orgs: orgs.map((org, i) => ({
      handle: org.handle,
      created: day(org.created_at),
      created_week: isoWeek(weekStart(weekOf(org.created_at))),
      members: org.members,
      devices: org.devices,
      api_tokens: org.api_tokens,
      last_device_use: iso(org.last_device_use),
      hub: i < asked.length ? hubs[i] : { error: "not asked: over the per-request limit" },
    })),
    ...(orgs.length > asked.length ? { truncated: { hubs_asked: asked.length, orgs: orgs.length } } : {}),
  });
}
