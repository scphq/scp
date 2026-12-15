import { LIMITS, parseFrame, RelayError, sha256Hex, type Sql, type SqlValue, stripControl } from "@scp-dev/core";
import {
  type AccountMember,
  DIRECTORY_MAX,
  emptyHubStats,
  GRAPH_MINUTES,
  type HubConn,
  type HubDeps,
  type HubLimits,
  type HubSocket,
  parseHubLimits,
  RelayHub,
  STATS_WEEKS_MAX,
  WEEK_MS,
} from "@scp-dev/hub";
import { DurableObject } from "cloudflare:workers";
import type { Env } from "../env";
import { DASH_BINDING_HEADER, DASH_HEADER, GRANT_HEADER, grantChecker, ORG_HEADER, parseGrant } from "./grant";
import { JUDGE_HEADER, judgeSetup } from "./judge";

export const HUB_TAG = "hub";
/** a dashboard's read-only event stream; its attachment names the member who opened it */
export const DASH_TAG = "dash";
const ORG_KEY = "hub:org";
const JUDGE_KEY = "hub:judge";
const REVIEW_PROBE_RETRY_MS = 10 * 60_000;
const HANDLE = /^[a-z0-9][a-z0-9-]{0,63}$/;

/** the demo relay lifts capacity caps */
export const NO_LIMITS: Partial<HubLimits> = {
  machines: Infinity,
  endpoints: Infinity,
  sockets: Infinity,
  frameBytes: Infinity,
  storedBytes: Infinity,
};

/** the header the Worker names the signed-in member with on `/obj/*` and `/dash?obj=1`: `{member, name, role, scoped}` as JSON */
export const OBJ_CALLER_HEADER = "x-scp-obj-caller";

/**
 * a dashboard socket's attachment: its member, what it ends with (the sign-in session's hash or the credential's id, and when it
 * expires), and with `?obj=1` the objectives caller and its last unread count
 */
type DashAttachment = {
  dash: string;
  session?: string;
  token?: string;
  expires?: number;
  obj?: { member: string; role: "owner" | "admin" | "member" | null; unread: number };
};

function dashBinding(request: Request): Pick<DashAttachment, "session" | "token" | "expires"> {
  try {
    const raw = JSON.parse(request.headers.get(DASH_BINDING_HEADER) ?? "") as Record<string, unknown>;
    return {
      ...(typeof raw.session === "string" ? { session: raw.session } : {}),
      ...(typeof raw.token === "string" ? { token: raw.token } : {}),
      ...(typeof raw.expires === "number" ? { expires: raw.expires } : {}),
    };
  } catch {
    return {};
  }
}

/** the dashboard sockets still open, closing those whose sign-in or credential expired */
function liveDash(sockets: WebSocket[], now: number): { ws: WebSocket; att: DashAttachment | null }[] {
  const out: { ws: WebSocket; att: DashAttachment | null }[] = [];
  for (const ws of sockets) {
    let att: DashAttachment | null;
    try {
      att = ws.deserializeAttachment() as DashAttachment | null;
    } catch {
      continue;
    }
    if (att?.expires !== undefined && att.expires <= now) {
      try {
        ws.close(4001, "session ended");
      } catch {}
      continue;
    }
    out.push({ ws, att });
  }
  return out;
}

/** the objectives caller the Worker vouches for, or null */
function objCaller(
  request: Request,
): { member: string; name: string; role: "owner" | "admin" | "member" | null; scoped: boolean; credential?: string; expires?: number } | null {
  try {
    const raw = JSON.parse(request.headers.get(OBJ_CALLER_HEADER) ?? "") as Record<string, unknown>;
    if (typeof raw.member !== "string" || !/^mb_[A-Za-z0-9_-]{1,64}$/.test(raw.member)) return null;
    const role = raw.role === "owner" || raw.role === "admin" || raw.role === "member" ? raw.role : null;
    return {
      member: raw.member,
      name: typeof raw.name === "string" ? raw.name.slice(0, 128) : raw.member,
      role,
      scoped: raw.scoped !== false,
      ...(typeof raw.credential === "string" ? { credential: raw.credential } : {}),
      ...(typeof raw.expires === "number" && Number.isFinite(raw.expires) ? { expires: raw.expires } : {}),
    };
  } catch {
    return null;
  }
}

/** the most members an org's objectives directory lists */
export { DIRECTORY_MAX };

/** an org's members as objectives names them (`mb_<user id>`, by email, with the org role), read from D1 for each objectives call */
export async function orgMembers(db: D1Database, handle: string): Promise<AccountMember[]> {
  const { results, success } = await db
    .prepare(
      "SELECT m.user_id AS id, u.email AS name, m.role AS role, m.created_at AS since FROM memberships m JOIN orgs o ON o.id = m.org_id JOIN users u ON u.id = m.user_id WHERE o.handle = ? ORDER BY m.created_at, m.user_id LIMIT ?",
    )
    .bind(handle, DIRECTORY_MAX)
    .all<AccountMember>();
  if (!success || results.length >= DIRECTORY_MAX) throw new RelayError("unavailable", "Incomplete objectives directory");
  return results;
}

/** Prove JSON predicates, trigger abort and rollback before advertising review on this runtime. */
function supportsReviewGuards(storage: DurableObjectStorage): boolean {
  const { sql } = storage;
  let inserting = false;
  try {
    sql.exec("DROP TABLE IF EXISTS obj_review_probe");
    storage.transactionSync(() => {
      sql.exec("CREATE TABLE obj_review_probe (settings TEXT)");
      sql.exec(`CREATE TRIGGER obj_review_probe_write BEFORE INSERT ON obj_review_probe
        WHEN json_valid('{bad') = 0 AND json_valid(NEW.settings)
          AND json_type(NEW.settings, '$.review') = 'object'
          AND json_extract(NEW.settings, '$.review.mode') = 'required'
        BEGIN SELECT RAISE(ABORT, 'review probe refused'); END`);
      inserting = true;
      sql.exec("INSERT INTO obj_review_probe VALUES (?)", '{"review":{"mode":"required"}}');
      throw new Error("review probe passed an unsafe write");
    });
  } catch (e) {
    if (!inserting || !String(e).includes("review probe refused")) return false;
    try {
      return !sql.exec("SELECT 1 FROM sqlite_master WHERE name = 'obj_review_probe'").toArray().length;
    } catch {
      return false;
    }
  }
  return false;
}

/** each socket's hub view, rebuilt from its attachment once per instance */
const hubSockets = new WeakMap<WebSocket, HubSocket>();
const webSockets = new WeakMap<HubSocket, WebSocket>();

function hubSocketOf(ws: WebSocket): HubSocket | null {
  const known = hubSockets.get(ws);
  if (known) return known;
  let conn: HubConn | null;
  try {
    conn = ws.deserializeAttachment() as HubConn | null;
  } catch {
    return null;
  }
  if (!conn || typeof conn.id !== "string" || !conn.grant) return null;
  const socket: HubSocket = {
    conn,
    send: (text) => ws.send(text),
    close: (code, reason) => {
      try {
        ws.close(code, reason);
      } catch {}
    },
  };
  hubSockets.set(ws, socket);
  webSockets.set(socket, ws);
  return socket;
}

const error = (status: number, code: string, message: string): Response => Response.json({ error: code, message }, { status });

function relayError(e: unknown): Response {
  if (!(e instanceof RelayError)) throw e;
  return error(e.code === "not_found" ? 404 : e.code === "invalid_params" ? 400 : 409, e.code, e.message);
}

const text = (v: unknown, max: number): string | null => (typeof v === "string" && v.trim() && v.length <= max ? v.trim() : null);

/**
 * One org's hub (`idFromName("hub:" + orgId)`): its machines, endpoints and deliveries in SQLite, its sockets
 * hibernating. Only the Worker reaches it, with the grant and org handle in internal headers.
 */
export class OrgHub extends DurableObject<Env> {
  private readonly deps: HubDeps;
  private readonly hub: RelayHub;
  private org: string | null = null;
  private nextReviewProbe = -Infinity;
  /** the org's judge flag as stored, loaded once */
  private judgeOn: boolean | null = null;
  /** the flag the hub's judge is configured for */
  private judging: boolean | null = null;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    const storage = ctx.storage.sql;
    const sql: Sql = {
      all: <T>(query: string, ...params: SqlValue[]) => storage.exec(query, ...params).toArray() as T[],
    };
    this.deps = {
      sql,
      hash: sha256Hex,
      transaction: (fn) => ctx.storage.transactionSync(fn),
      sockets: () =>
        ctx.getWebSockets(HUB_TAG).flatMap((ws) => {
          const socket = hubSocketOf(ws);
          return socket ? [socket] : [];
        }),
      save: (socket) => webSockets.get(socket)?.serializeAttachment(socket.conn),
      log: (event, fields) => console.log(JSON.stringify({ event, ...fields })),
      fetch: (url, init) => fetch(url, init),
      ...(env.SCP_TEST_HOOKS === "1" && env.SCP_TEST_HOST_WRITE_FAILS ? { hostWriteFails: env.SCP_TEST_HOST_WRITE_FAILS } : {}),
      limits: {
        ...NO_LIMITS,
        ...(env.SCP_LIMITS !== undefined ? parseHubLimits(JSON.parse(env.SCP_LIMITS), "SCP_LIMITS") : {}),
      },
      dashboard: (event) => {
        const text = JSON.stringify(event);
        for (const { ws } of liveDash(ctx.getWebSockets(DASH_TAG), Date.now())) {
          try {
            ws.send(text);
          } catch {}
        }
      },
      objDirectory: () => orgMembers(env.DB, this.org ?? ""),
      objDashboard: (frame, sees, render) => {
        const text = JSON.stringify(frame);
        let sent = false;
        let failed = false;
        for (const { ws, att } of liveDash(ctx.getWebSockets(DASH_TAG), Date.now())) {
          try {
            if (!att?.obj || !sees({ member: att.obj.member, role: att.obj.role })) continue;
            if (frame.type === "obj_inbox") {
              if (frame.unread !== att.obj.unread) {
                ws.serializeAttachment({ ...att, obj: { ...att.obj, unread: frame.unread } });
                ws.send(text);
                sent = true;
              }
              continue;
            }
            ws.send(render ? JSON.stringify(render({ member: att.obj.member, role: att.obj.role })) : text);
            sent = true;
            if (frame.type === "obj") {
              const unread = this.hub.objUnread(att.obj.member);
              if (unread !== att.obj.unread) {
                ws.serializeAttachment({ ...att, obj: { ...att.obj, unread } });
                ws.send(JSON.stringify({ type: "obj_inbox", at: new Date().toISOString(), unread }));
              }
            }
          } catch (error) {
            failed = true;
            console.log(
              JSON.stringify({ event: "relay_obj_dashboard_failed", org: this.org, type: frame.type, error: error instanceof Error ? error.name : "error" }),
            );
          }
        }
        if (failed && !sent && frame.type !== "obj_inbox") throw new Error("dashboard delivery failed");
        return sent;
      },
    };
    this.hub = new RelayHub(this.deps);
  }

  protected reviewProbeNow(): number {
    return Date.now();
  }

  private init(user: string): void {
    const now = this.reviewProbeNow();
    if (this.deps.reviews !== true && now >= this.nextReviewProbe) {
      this.nextReviewProbe = now + REVIEW_PROBE_RETRY_MS;
      if (supportsReviewGuards(this.ctx.storage)) this.hub.enableReviews();
      else this.deps.reviews = false;
    }
    this.hub.init({ user });
  }

  /** inits the hub with the stored org handle; false when the object never served a request */
  private async ready(): Promise<boolean> {
    this.org ??= (await this.ctx.storage.get<string>(ORG_KEY)) ?? null;
    if (!this.org) return false;
    this.init(this.org);
    await this.judge();
    return true;
  }

  /** configures the hub's judge for the org's flag (`on` when given, stored); only with a model and key in the env does it judge */
  private async judge(on?: boolean): Promise<void> {
    this.judgeOn ??= (await this.ctx.storage.get<boolean>(JUDGE_KEY)) ?? false;
    if (on !== undefined && on !== this.judgeOn) {
      await this.ctx.storage.put(JUDGE_KEY, on);
      this.judgeOn = on;
    }
    if (this.judging === this.judgeOn) return;
    this.judging = this.judgeOn;
    const setup = this.judgeOn ? judgeSetup(this.env) : null;
    this.hub.configureJudge(setup?.policy, setup?.options);
  }

  override async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    if (request.method === "POST" && url.pathname === "/grant/revoke") {
      const body = (await request.json().catch(() => null)) as { tokenId?: unknown; actorId?: unknown } | null;
      const match = {
        ...(typeof body?.tokenId === "string" ? { tokenId: body.tokenId } : {}),
        ...(typeof body?.actorId === "string" ? { actorId: body.actorId } : {}),
      };
      if (!match.tokenId && !match.actorId) return error(400, "invalid_request", "Name a tokenId or an actorId.");
      let shut = 0;
      for (const ws of this.ctx.getWebSockets(DASH_TAG)) {
        const att = ws.deserializeAttachment() as DashAttachment | null;
        if (match.actorId && att?.dash === match.actorId) ws.close(4003, "membership ended");
        else if (match.tokenId && att?.token === match.tokenId) ws.close(4003, "credential revoked");
        else continue;
        shut++;
      }
      if (!(await this.ready())) return Response.json({ closed: shut });
      const closed = this.hub.revoke(match) + shut;
      await this.arm();
      return Response.json({ closed });
    }
    if (request.method === "POST" && url.pathname === "/dash/close") {
      const body = (await request.json().catch(() => null)) as { session?: unknown } | null;
      if (typeof body?.session !== "string") return error(400, "invalid_request", "Name the session.");
      let closed = 0;
      for (const ws of this.ctx.getWebSockets(DASH_TAG)) {
        if ((ws.deserializeAttachment() as DashAttachment | null)?.session !== body.session) continue;
        ws.close(4001, "session ended");
        closed++;
      }
      this.hub.endCredential(body.session);
      return Response.json({ closed });
    }
    if (request.method === "POST" && url.pathname === "/judge") {
      const body = (await request.json().catch(() => null)) as { enabled?: unknown } | null;
      if (typeof body?.enabled !== "boolean") return error(400, "invalid_request", "enabled is true or false.");
      await this.judge(body.enabled);
      return Response.json({ enabled: body.enabled, configured: judgeSetup(this.env) !== null });
    }
    if (url.pathname === "/holds" || url.pathname.startsWith("/holds/")) return this.holdRoute(request, url);
    if (request.method === "GET" && url.pathname === "/overview") {
      if (!(await this.ready())) return Response.json({ machines: [], endpoints: [], activity: [] });
      return Response.json(this.hub.overview());
    }
    if (request.method === "GET" && url.pathname === "/topics") return Response.json({ topics: (await this.ready()) ? this.hub.topicBoard() : [] });
    if (request.method === "GET" && url.pathname === "/stats") {
      const now = Date.now();
      const since = Number(url.searchParams.get("since"));
      if (!Number.isSafeInteger(since) || since > now || since < now - (STATS_WEEKS_MAX + 1) * WEEK_MS)
        return error(400, "invalid_request", "since is a time in the last 27 weeks, in Unix milliseconds.");
      if (!(await this.ready())) return Response.json({ judge: false, ...emptyHubStats(since, now) });
      return Response.json({ judge: this.judgeOn === true, ...this.hub.stats(since) });
    }
    if (request.method === "GET" && url.pathname === "/dash") {
      const user = request.headers.get(DASH_HEADER);
      if (!user) return error(403, "invalid_grant", "Name the member.");
      if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") return error(426, "upgrade_required", "The event stream is a WebSocket.");
      const pair = new WebSocketPair();
      const [client, server] = [pair[0], pair[1]];
      this.ctx.acceptWebSocket(server, [DASH_TAG]);
      const caller = url.searchParams.get("obj") === "1" ? (objCaller(request) ?? { member: `mb_${user}`, role: null }) : null;
      server.serializeAttachment({
        dash: user,
        ...dashBinding(request),
        ...(caller ? { obj: { member: caller.member, role: caller.role, unread: -1 } } : {}),
      } satisfies DashAttachment);
      server.send(JSON.stringify({ type: "hello", at: new Date().toISOString() }));
      return new Response(null, { status: 101, webSocket: client });
    }
    if (url.pathname === "/obj/rpc" || url.pathname === "/obj/bootstrap") {
      const caller = objCaller(request);
      if (!caller) return error(403, "invalid_grant", "Name the member.");
      const org = request.headers.get(ORG_HEADER);
      if (org && HANDLE.test(org) && this.org !== org && !(await this.ctx.storage.get<string>(ORG_KEY))) {
        await this.ctx.storage.put(ORG_KEY, org);
        this.org = org;
      }
      if (!(await this.ready())) return error(404, "not_found", "This org has no hub yet.");
      if (url.pathname === "/obj/bootstrap" && request.method === "GET") {
        try {
          return Response.json(await this.hub.objBootstrap(caller));
        } catch (e) {
          if (e instanceof RelayError && e.code === "unavailable") return error(503, e.code, e.message);
          return relayError(e);
        }
      }
      if (url.pathname === "/obj/rpc" && request.method === "POST") {
        const parsed = parseFrame(await request.text());
        if ("refusal" in parsed) return Response.json(parsed.refusal);
        const result = await this.hub.objRpc(caller, parsed.value);
        await this.arm();
        return Response.json(result);
      }
      return error(405, "method_not_allowed", "GET /obj/bootstrap or POST /obj/rpc.");
    }
    if (request.method === "GET" && url.pathname === "/graph") {
      const minutes = Number(url.searchParams.get("minutes") ?? GRAPH_MINUTES);
      if (!(await this.ready())) return Response.json({ minutes: GRAPH_MINUTES, machines: [], nodes: [], edges: [] });
      return Response.json(this.hub.graph(minutes));
    }
    const route =
      url.pathname === "/ws" && request.method === "GET"
        ? "ws"
        : url.pathname === "/rpc" && request.method === "POST"
          ? "rpc"
          : url.pathname === "/mcp"
            ? "mcp"
            : null;
    if (!route) return error(404, "not_found", "Not found.");
    const grant = parseGrant(request.headers.get(GRANT_HEADER));
    const org = request.headers.get(ORG_HEADER);
    if (!grant || !org || !HANDLE.test(org)) return error(403, "invalid_grant", "Invalid hub grant.");
    if (route === "ws" && request.headers.get("upgrade")?.toLowerCase() !== "websocket") return error(426, "upgrade_required", "The hub is a WebSocket.");
    this.org ??= (await this.ctx.storage.get<string>(ORG_KEY)) ?? null;
    if (this.org !== org) {
      await this.ctx.storage.put(ORG_KEY, org);
      this.org = org;
    }
    this.init(org);
    const judged = request.headers.get(JUDGE_HEADER);
    await this.judge(judged === "1" ? true : judged === "0" ? false : undefined);
    if (route === "ws") {
      if (this.hub.full()) return error(429, "too_many_sockets", "This org has too many hub connections open.");
      const pair = new WebSocketPair();
      const [client, server] = [pair[0], pair[1]];
      this.ctx.acceptWebSocket(server, [HUB_TAG]);
      server.serializeAttachment(RelayHub.connection(grant));
      await this.arm();
      return new Response(null, { status: 101, webSocket: client });
    }
    if (route === "mcp") {
      const client = request.headers.get("x-scp-hub-client") ?? "";
      if (!/^[a-z][a-z0-9-]{0,30}$/.test(client)) return error(400, "invalid_client", "Invalid client label.");
      let body: unknown = null;
      if (request.method !== "GET" && request.method !== "HEAD") {
        const reader = request.body?.getReader();
        const decoder = new TextDecoder();
        let size = 0;
        let raw = "";
        if (reader) {
          for (;;) {
            const chunk = await reader.read();
            if (chunk.done) break;
            size += chunk.value.byteLength;
            if (size > 1_048_576) {
              await reader.cancel();
              return error(413, "body_too_large", "Request body is too large.");
            }
            raw += decoder.decode(chunk.value, { stream: true });
          }
          raw += decoder.decode();
        }
        if (raw) {
          try {
            body = JSON.parse(raw);
          } catch {
            return error(400, "invalid_json", "Invalid JSON.");
          }
        }
      }
      const result = await this.hub.mcp(grant, { method: request.method, session: request.headers.get("mcp-session-id"), client, body });
      const headers = new Headers(result.headers);
      if (result.body !== null) headers.set("content-type", "application/json");
      await this.arm();
      return new Response(result.body === null ? null : JSON.stringify(result.body), { status: result.status, headers });
    }
    const parsed = parseFrame(await request.text());
    if ("refusal" in parsed) return Response.json(parsed.refusal);
    const result = await this.hub.batch(grant, parsed.value);
    await this.arm();
    return Response.json(result);
  }

  override async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (this.ctx.getTags(ws).includes(DASH_TAG)) {
      if (message === "ping") ws.send("pong");
      return;
    }
    const socket = hubSocketOf(ws);
    if (!socket || !(await this.ready())) return;
    await this.hub.message(socket, message);
    await this.arm();
  }

  override async webSocketClose(ws: WebSocket, code: number): Promise<void> {
    const socket = hubSocketOf(ws);
    if (socket && (await this.ready())) this.hub.closed(socket);
    try {
      ws.close(code === 1005 || code === 1006 ? 1000 : code, "closing");
    } catch {}
  }

  override async webSocketError(ws: WebSocket): Promise<void> {
    const socket = hubSocketOf(ws);
    if (socket && (await this.ready())) this.hub.closed(socket);
  }

  /** revalidates every socket's grant against D1, sweeps, and deletes the storage of an org idle long enough */
  override async alarm(): Promise<void> {
    if (!(await this.ready())) return;
    const check = grantChecker(this.env.DB, Date.now());
    const next = await this.hub.alarm(check);
    if (check.grants) console.log(JSON.stringify({ event: "relay_revalidate", org: this.org, grants: check.grants, queries: check.queries }));
    if (this.hub.purgeDue()) {
      await this.ctx.storage.deleteAlarm();
      await this.ctx.storage.deleteAll();
      this.org = null;
      this.judgeOn = null;
      this.hub.reset();
      return;
    }
    if (next !== null) await this.ctx.storage.setAlarm(next);
  }

  /** GET /holds, POST /holds/release {id, by} and POST /holds/refuse {id, reason, by}: the dashboard's review of held messages */
  private async holdRoute(request: Request, url: URL): Promise<Response> {
    const ready = await this.ready();
    if (request.method === "GET" && url.pathname === "/holds") {
      if (!ready) return Response.json({ holds: [] });
      try {
        return Response.json({ holds: this.hub.holds(url.searchParams.get("state") ?? undefined) });
      } catch (e) {
        if (e instanceof RelayError && e.code === "not_found") return Response.json({ holds: [] });
        return relayError(e);
      }
    }
    if (request.method !== "POST") return error(404, "not_found", "Not found.");
    const body = (await request.json().catch(() => null)) as Record<string, unknown> | null;
    const id = text(body?.id, 128);
    const by = text(body?.by, 254);
    if (!id || !by) return error(400, "invalid_request", "Name the hold's id and who reviewed it.");
    if (!ready) return error(404, "not_found", `No held message ${id}.`);
    try {
      if (url.pathname === "/holds/release") {
        const result = await this.hub.holdRelease(id, { by });
        await this.arm();
        return Response.json(result);
      }
      if (url.pathname === "/holds/refuse") {
        const reason = text(body?.reason, LIMITS.noteChars);
        if (!reason) return error(400, "invalid_request", `Give a reason of at most ${LIMITS.noteChars} characters.`);
        const hold = this.hub.holdRefuse(id, stripControl(reason), by);
        await this.arm();
        return Response.json(hold);
      }
    } catch (e) {
      return relayError(e);
    }
    return error(404, "not_found", "Not found.");
  }

  private async arm(next = this.hub.nextAlarm()): Promise<void> {
    if (next === null) return;
    const current = await this.ctx.storage.getAlarm();
    if (current === null || next < current) await this.ctx.storage.setAlarm(next);
  }
}
