import { ROLLOUT_CACHE_S, ROLLOUT_DEFAULTS, ROLLOUT_ID, type RolloutState, type RolloutStatus } from "@scp-dev/core";
import type { Env } from "./env";
import { HttpError, json, readJson, safeEqual } from "./util";

const KEY = "current";
/** an updating rollout's timing for bridges that dropped without a notice: read every 15 s, try the hub again every 2 min, spread over 30 s */
const UPDATING = { wait_s: 120, poll_s: 15, jitter_s: 30 } as const;
const ACTIONS = ["begin", "step", "done", "abort"] as const;

interface Stored {
  id: string;
  state: RolloutState;
  version: string | null;
  step: number | null;
  steps: number | null;
}

const statusUrl = (req: Request): string => new URL("/v1/rollout", req.url).toString();

function statusOf(stored: Stored | null, env: Env): RolloutStatus {
  const { id: _, ...timing } = ROLLOUT_DEFAULTS;
  if (!stored) return { ...timing, id: env.CF_VERSION_METADATA?.id ?? "none", state: "done" };
  return {
    ...(stored.state === "updating" ? UPDATING : timing),
    id: stored.id,
    state: stored.state,
    ...(stored.version === null ? {} : { version: stored.version }),
    ...(stored.step === null ? {} : { step: stored.step }),
    ...(stored.steps === null ? {} : { steps: stored.steps }),
  };
}

const current = (env: Env): Promise<Stored | null> =>
  env.DB.prepare("SELECT id, state, version, step, steps FROM rollouts WHERE key = ?").bind(KEY).first<Stored>();

/** `GET /v1/rollout`: from the edge cache, else D1; never an org's hub */
export async function rolloutStatus(req: Request, env: Env, ctx: ExecutionContext | undefined): Promise<Response> {
  if (req.method !== "GET" && req.method !== "HEAD") throw new HttpError(405, "method_not_allowed", "GET the rollout status.");
  const key = new Request(statusUrl(req));
  const cache = typeof caches === "undefined" ? null : caches.default;
  const hit = await cache?.match(key);
  if (hit) return hit;
  const response = json(statusOf(await current(env), env), 200, { "cache-control": `public, max-age=${ROLLOUT_CACHE_S}` });
  if (cache) {
    const put = cache.put(key, response.clone());
    if (ctx) ctx.waitUntil(put);
    else await put;
  }
  return response;
}

const count = (v: unknown, name: string): number => {
  if (!Number.isInteger(v) || (v as number) < 0 || (v as number) > 100) throw new HttpError(400, "invalid_request", `${name} is a whole number from 0 to 100.`);
  return v as number;
};

/**
 * `POST /v1/admin/rollout` with the deployment's ROLLOUT_SECRET: begin, step, done or abort, as the rollout script steps a deploy. Each
 * transition is one conditional write, so a late step of an older rollout never overwrites a newer one or revives a finished one.
 */
export async function rolloutAdmin(req: Request, env: Env): Promise<Response> {
  const secret = env.ROLLOUT_SECRET;
  if (!secret) throw new HttpError(404, "not_found", "Not found.");
  if (req.method !== "POST") throw new HttpError(405, "method_not_allowed", "POST a rollout action.");
  const header = req.headers.get("authorization") ?? "";
  if (!header.startsWith("Bearer ") || !safeEqual(header.slice(7), secret)) throw new HttpError(401, "unauthorized", "The rollout secret is not valid.");
  const body = await readJson(req);
  const action = body.action;
  if (!ACTIONS.includes(action as (typeof ACTIONS)[number])) throw new HttpError(400, "invalid_request", `action is one of ${ACTIONS.join(", ")}.`);
  if (typeof body.id !== "string" || !ROLLOUT_ID.test(body.id)) throw new HttpError(400, "invalid_request", "id names the rollout.");
  const now = Date.now();
  let changed: number;
  if (action === "begin") {
    if (typeof body.version !== "string" || !ROLLOUT_ID.test(body.version)) throw new HttpError(400, "invalid_request", "version is the Worker version id.");
    const steps = count(body.steps, "steps");
    const done = await env.DB.prepare(
      `INSERT INTO rollouts (key, id, state, version, step, steps, at) VALUES (?, ?, 'updating', ?, 0, ?, ?)
       ON CONFLICT (key) DO UPDATE SET id = excluded.id, state = 'updating', version = excluded.version, step = 0, steps = excluded.steps, at = excluded.at
       WHERE rollouts.id <> excluded.id`,
    )
      .bind(KEY, body.id, body.version, steps, now)
      .run();
    changed = done.meta.changes;
  } else if (action === "step") {
    const done = await env.DB.prepare(`UPDATE rollouts SET step = ?, at = ? WHERE key = ? AND id = ? AND state = 'updating' AND step < ?`)
      .bind(count(body.step, "step"), now, KEY, body.id, count(body.step, "step"))
      .run();
    changed = done.meta.changes;
  } else {
    const done = await env.DB.prepare(`UPDATE rollouts SET state = ?, at = ? WHERE key = ? AND id = ? AND state = 'updating'`)
      .bind(action === "done" ? "done" : "aborted", now, KEY, body.id)
      .run();
    changed = done.meta.changes;
  }
  if (!changed) throw new HttpError(409, "conflict", "That is not the rollout under way, or it is already past this step.");
  if (typeof caches !== "undefined") await caches.default.delete(new Request(statusUrl(req)));
  return json(statusOf(await current(env), env));
}
