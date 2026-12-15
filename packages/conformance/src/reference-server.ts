import { Database } from "bun:sqlite";
import { timingSafeEqual } from "node:crypto";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { parseArgs } from "node:util";
import {
  type CrossAccountLink,
  newId,
  parseFrame,
  PASS_GATE,
  RelayError,
  RESERVED_ACCOUNTS,
  ROLLOUT_CACHE_S,
  ROLLOUT_DEFAULTS,
  sha256Hex,
  type Sql,
  type SqlValue,
  type XContact,
} from "@scp-dev/core";
import {
  HUB_LIMITS,
  type HubGrant,
  type HubDeps,
  type HubLimits,
  type HubRole,
  type HubSocket,
  type HubWakeOptions,
  isoWeek,
  judgeFromEnv,
  parseHubLimits,
  RelayHub,
  STATS_WEEKS_MAX,
  sumHubStats,
  weekOf,
  weekStart,
} from "@scp-dev/hub";
import type { ServerWebSocket } from "bun";
import { type ReviewFixture, seedReviewFixture } from "./objectives/review-fixtures";
import type { ContactOp, ContactOptions, MintOptions } from "./targets";

// Admin requests use a random per-target secret in SCP_CONFORMANCE_ADMIN.
// Credentials are hashed in credentials.db; each account has its own hub database.
const { values } = parseArgs({
  options: {
    listen: { type: "string", default: "127.0.0.1:0" },
    dir: { type: "string" },
    limit: { type: "string", multiple: true },
    wake: { type: "string", multiple: true },
    "cors-origin": { type: "string", multiple: true },
    "no-topics": { type: "boolean" },
  },
});
const limits: Partial<HubLimits> = {
  ...(process.env.SCP_LIMITS !== undefined ? parseHubLimits(JSON.parse(process.env.SCP_LIMITS), "SCP_LIMITS") : {}),
  ...Object.fromEntries(
    (values.limit ?? []).flatMap((entry) => {
      const [key, raw] = entry.split("=");
      const value = Number(raw);
      if (!key || raw === undefined || Number.isNaN(value) || value < 0) throw new Error("--limit requires name=nonnegative-number");
      if (key in HUB_LIMITS) return [[key, value]];
      console.warn(`--limit: ignoring unknown limit ${key}`);
      return [];
    }),
  ),
};
const frameBytes = limits.frameBytes ?? HUB_LIMITS.frameBytes;
const wake: Partial<HubWakeOptions> = Object.fromEntries(
  (values.wake ?? []).map((entry) => {
    const [key, raw] = entry.split("=");
    if (!key || raw === undefined) throw new Error("--wake requires name=value");
    return [key, key === "crossAccount" ? raw === "true" : Number(raw)];
  }),
);
if (!values.dir || !process.env.SCP_CONFORMANCE_ADMIN) throw new Error("--dir and SCP_CONFORMANCE_ADMIN are required");
const dir = values.dir;
mkdirSync(dir, { recursive: true });
/** a fixture that needs no crash durability: without fsync, a disk busy with other writes cannot stall a test */
function open(file: string) {
  const db = new Database(join(dir, file));
  db.run("PRAGMA journal_mode = WAL");
  db.run("PRAGMA synchronous = OFF");
  return db;
}
const credentials = open("credentials.db");
credentials.exec(
  `CREATE TABLE IF NOT EXISTS tokens (hash TEXT PRIMARY KEY, id TEXT, account TEXT, member TEXT, device INTEGER, name TEXT, role TEXT, revoked INTEGER DEFAULT 0, expires_at INTEGER, created_at INTEGER)`,
);
if (!(credentials.query("PRAGMA table_info(tokens)").all() as { name: string }[]).some((c) => c.name === "created_at"))
  credentials.exec("ALTER TABLE tokens ADD COLUMN created_at INTEGER");
credentials.exec(`CREATE TABLE IF NOT EXISTS contacts (account TEXT, peer TEXT, state TEXT, config TEXT, PRIMARY KEY (account, peer));
CREATE TABLE IF NOT EXISTS members (account TEXT, member TEXT, role TEXT, since INTEGER, PRIMARY KEY (account, member));
CREATE TABLE IF NOT EXISTS contact_invites (account TEXT, at INTEGER);
CREATE TABLE IF NOT EXISTS judge (account TEXT PRIMARY KEY, enabled INTEGER);
CREATE TABLE IF NOT EXISTS devices (hash TEXT PRIMARY KEY, user_code TEXT UNIQUE, label TEXT, expires_at INTEGER, last_poll_at INTEGER, state TEXT, account TEXT, member TEXT)`);
type Config = Pick<XContact, "allow" | "dir" | "limits">;
const defaults = (): Config => ({ allow: [{ machine: "*", sel: "tree:root" }], dir: "both", limits: null });
type ContactRow = { account: string; peer: string; state: string; config: string };
const contactRow = (a: string, b: string) => credentials.query("SELECT * FROM contacts WHERE account = ? AND peer = ?").get(a, b) as ContactRow | null;
const saveContact = (a: string, b: string, state: string, config: Config) =>
  credentials.query("INSERT OR REPLACE INTO contacts VALUES (?, ?, ?, ?)").run(a, b, state, JSON.stringify(config));
function changeContact(op: ContactOp, a: string, b: string, opts: ContactOptions) {
  credentials.transaction(() => {
    if (a === b || ![a, b].every((name) => credentials.query("SELECT 1 FROM tokens WHERE account = ?").get(name))) throw new Error("unknown account");
    const here = contactRow(a, b);
    const there = contactRow(b, a);
    const activate = () => {
      for (const name of [a, b]) {
        const n = credentials.query("SELECT COUNT(*) AS n FROM contacts WHERE account = ? AND state = 'active'").get(name) as { n: number };
        if (n.n >= 50) throw new Error("contact capacity");
      }
      saveContact(a, b, "active", defaults());
      saveContact(b, a, "active", defaults());
    };
    switch (op) {
      case "invite":
        if (here?.state === "blocked") break;
        if (here?.state === "pending_in" && there?.state === "pending_out") activate();
        else if (!there) {
          const day = Math.floor(Date.now() / 86400000) * 86400000;
          const n = credentials.query("SELECT COUNT(*) AS n FROM contact_invites WHERE account = ? AND at >= ?").get(a, day) as { n: number };
          if (n.n >= 20) throw new Error("invite capacity");
          credentials.query("DELETE FROM contact_invites WHERE account = ? AND at < ?").run(a, day);
          credentials.query("INSERT INTO contact_invites VALUES (?, ?)").run(a, Date.now());
          saveContact(a, b, "pending_out", { ...defaults(), allow: [] });
          saveContact(b, a, "pending_in", { ...defaults(), allow: [] });
        }
        break;
      case "accept":
        if (here?.state !== "pending_in" || there?.state === "blocked") throw new Error("contact conflict");
        activate();
        break;
      case "decline":
        credentials.query("DELETE FROM contacts WHERE account = ? AND peer = ? AND state = 'pending_in'").run(a, b);
        break;
      case "revoke":
        credentials.query("DELETE FROM contacts WHERE ((account = ? AND peer = ?) OR (account = ? AND peer = ?)) AND state != 'blocked'").run(a, b, b, a);
        break;
      case "block":
        saveContact(a, b, "blocked", { ...defaults(), allow: [] });
        credentials.query("DELETE FROM contacts WHERE account = ? AND peer = ?").run(b, a);
        break;
      case "update": {
        if (here?.state !== "active") throw new Error("contact conflict");
        const config: Config = { ...JSON.parse(here.config), ...opts };
        const machine = (s: string) => /^[a-z0-9][a-z0-9-]{0,31}$/.test(s);
        if (
          config.allow.length > 32 ||
          !["in", "out", "both"].includes(config.dir) ||
          config.allow.some(
            (e) =>
              (e.machine !== "*" && !machine(e.machine)) || (e.sel !== "tree:root" && !/^ep:[a-z0-9][a-z0-9-]{0,31}\/[a-z0-9][a-z0-9._-]{0,62}$/.test(e.sel)),
          ) ||
          Object.values(config.limits ?? {}).some((n) => !Number.isInteger(n) || n < 1 || n > 10000)
        )
          throw new Error("invalid contact config");
        saveContact(a, b, "active", config);
        break;
      }
      default:
        throw new Error("unknown contact action");
    }
  })();
  return { account: a, peer: b, state: contactRow(a, b)?.state ?? null };
}
function linkOf(name: string): CrossAccountLink {
  const contact = (peer: string): XContact | null => {
    const row = contactRow(name, peer);
    return row?.state === "active" ? { peerId: peer, peerHandle: peer, ...JSON.parse(row.config) } : null;
  };
  return {
    self: { id: name, handle: name },
    contactByHandle: async (peer) => contact(peer),
    contactById: async (peer) => contact(peer),
    contacts: async () =>
      (credentials.query("SELECT peer FROM contacts WHERE account = ? AND state = 'active' ORDER BY peer").all(name) as { peer: string }[]).map(
        (row) => contact(row.peer)!,
      ),
    deliver: async (peer, message) => account(peer.peerHandle).hub.xreceive(name, JSON.parse(JSON.stringify(message))),
    list: async (peer) => account(peer.peerHandle).hub.xlist(name),
    topic: async (peer, call) => account(peer.peerHandle).hub.xtopic(name, JSON.parse(JSON.stringify(call))),
    deliverTopic: async (peer, delivery) => account(peer.peerHandle).hub.xtopicDeliver(name, JSON.parse(JSON.stringify(delivery))),
    gate: PASS_GATE,
  };
}
type Token = {
  hash: string;
  id: string;
  account: string;
  member: string;
  device: number;
  name: string;
  role: HubRole;
  revoked: number;
  expires_at: number | null;
};
type Account = { db: Database; hub: RelayHub; sockets: Map<ServerWebSocket<Data>, HubSocket> };
type Data = { account: string; grant: HubGrant; socket?: HubSocket; dashboard?: boolean; objectives?: boolean; unsubscribe?: () => void };
const objectiveListeners = new Map<string, Set<NonNullable<HubDeps["objDashboard"]>>>();
const dashboardListeners = new Map<string, Set<(event: unknown) => void>>();
function subscribe(name: string, listener: (event: unknown) => void) {
  let listeners = dashboardListeners.get(name);
  if (!listeners) {
    listeners = new Set();
    dashboardListeners.set(name, listeners);
  }
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
const accounts = new Map<string, Account>();
/** the operator's judge, as the hosted relay reads it from its env; each account's owners turn it on */
const env = process.env;
const judgeSetup = judgeFromEnv({
  JUDGE_MODEL: env.JUDGE_MODEL,
  JUDGE_PROVIDER: env.JUDGE_PROVIDER,
  JUDGE_BASE_URL: env.JUDGE_BASE_URL,
  JUDGE_API_KEY: env.JUDGE_API_KEY,
  OPENROUTER_API_KEY: env.OPENROUTER_API_KEY,
});
const judgeOn = (name: string) => (credentials.query("SELECT enabled FROM judge WHERE account = ?").get(name) as { enabled: number } | null)?.enabled === 1;
function configureJudge(name: string, hub: RelayHub) {
  hub.configureJudge(judgeSetup && judgeOn(name) ? judgeSetup.policy : undefined, judgeSetup?.options);
}
/** this process, in its rollout notices and status: a restarted server answers under a new id */
const instance = newId("relay");
let stopping = false;
function account(name: string): Account {
  const found = accounts.get(name);
  if (found) return found;
  const db = open(`${name}.db`);
  const sql: Sql = { all: <T>(query: string, ...params: SqlValue[]) => db.query(query).all(...params) as T[] };
  const sockets = new Map<ServerWebSocket<Data>, HubSocket>();
  const hub = new RelayHub({
    sql,
    hash: sha256Hex,
    transaction: (fn) => db.transaction(fn)(),
    sockets: () => [...sockets.values()],
    save: () => {},
    limits,
    instance,
    ...(env.SCP_TEST_HOOKS === "1" && env.SCP_TEST_HOST_WRITE_FAILS ? { hostWriteFails: env.SCP_TEST_HOST_WRITE_FAILS } : {}),
    crossAccount: linkOf(name),
    fetch: globalThis.fetch,
    ...(values["no-topics"] ? { topics: false } : {}),
    wake,
    objDirectory: () =>
      credentials.query("SELECT member AS id, member AS name, role, since FROM members WHERE account = ? AND role IS NOT NULL ORDER BY rowid").all(name) as {
        id: string;
        name: string;
        role: HubRole;
        since: number;
      }[],
    objDashboard: (...args) => {
      let sent = false;
      for (const listener of objectiveListeners.get(name) ?? []) if (listener(...args)) sent = true;
      return sent;
    },
    dashboard: (event) => {
      for (const listener of dashboardListeners.get(name) ?? []) listener(event);
    },
  });
  hub.init({ user: name });
  configureJudge(name, hub);
  const state = { db, hub, sockets };
  accounts.set(name, state);
  const alarm = () =>
    hub.alarm(async (grant) => {
      const token = credentials.query("SELECT revoked FROM tokens WHERE id = ?").get(grant.tokenId) as { revoked: number } | null;
      return !!token && !token.revoked;
    });
  const timer = setInterval(() => void alarm(), limits.revalidateMs ?? 300000);
  const expiry = setInterval(() => {
    if ([...sockets.values()].some((socket) => socket.conn.grant.expiresAt <= Date.now())) void alarm();
  }, 100);
  timer.unref();
  expiry.unref();
  return state;
}
function authenticate(request: Request): Token | Response {
  const header = request.headers.get("authorization");
  if (!header) return Response.json({ error: "unauthorized" }, { status: 401 });
  const secret = /^Bearer (\S+)$/.exec(header)?.[1];
  const token = secret ? (credentials.query("SELECT * FROM tokens WHERE hash = ?").get(sha256Hex(secret)) as Token | null) : null;
  if (!token) return Response.json({ error: "invalid" }, { status: 401 });
  if (token.revoked) return Response.json({ error: "revoked" }, { status: 401 });
  if (token.expires_at !== null && token.expires_at <= Date.now()) return Response.json({ error: "expired" }, { status: 401 });
  const membership = credentials.query("SELECT role FROM members WHERE account = ? AND member = ?").get(token.account, token.member) as {
    role: HubRole | null;
  };
  if (!membership?.role) return Response.json({ error: "unauthorized" }, { status: 401 });
  return { ...token, role: membership.role };
}
function grant(token: Token): HubGrant {
  return {
    tokenId: token.id,
    userId: token.account,
    actorId: token.member,
    scoped: !token.device,
    role: token.role,
    expiresAt: token.expires_at ?? Date.now() + 365 * 86400000,
    ...(!token.device ? { labels: { token: token.name } } : {}),
  };
}
function mint(account: string, member: string, opts: MintOptions) {
  const first = credentials.query("SELECT member FROM tokens WHERE account = ? ORDER BY rowid LIMIT 1").get(account) as { member: string } | null;
  const role = !first || first.member === member ? "owner" : "member";
  credentials.query("INSERT OR IGNORE INTO members VALUES (?, ?, ?, ?)").run(account, member, role, Date.now());
  const id = crypto.randomUUID();
  const token = `${opts.device ? "scp_d_" : "scp_t_"}${crypto.randomUUID().replaceAll("-", "")}`;
  credentials
    .query("INSERT INTO tokens (hash, id, account, member, device, name, role, expires_at, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")
    .run(
      sha256Hex(token),
      id,
      account,
      member,
      Number(!!opts.device),
      opts.name ?? "cli",
      role,
      opts.expiresIn === undefined ? null : Date.now() + opts.expiresIn * 1000,
      Date.now(),
    );
  return { token, credentialId: id };
}
/** the dashboard's judge toggle and hold review, for owners and admins */
async function judgeRoute(request: Request, path: string, token: Token, state: Account, json: (value: unknown, status?: number) => Response) {
  if (token.role !== "owner" && (token.role as string) !== "admin")
    return json({ error: "forbidden", message: "only owners and admins review held messages" }, 403);
  const bad = (message: string) => json({ error: "invalid_request", message }, 400);
  let body: Record<string, unknown> = {};
  if (request.method === "POST") {
    const parsed = await request.json().catch(() => null);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return bad("the body is a JSON object");
    body = parsed as Record<string, unknown>;
  }
  if (path === "/v1/dashboard/judge") {
    if (request.method === "POST") {
      if (typeof body.enabled !== "boolean") return bad("enabled is true or false");
      credentials.query("INSERT OR REPLACE INTO judge (account, enabled) VALUES (?, ?)").run(token.account, Number(body.enabled));
      configureJudge(token.account, state.hub);
    }
    return json({ enabled: judgeOn(token.account), configured: judgeSetup !== null });
  }
  try {
    if (path === "/v1/dashboard/holds") {
      return json({ holds: state.hub.holds(new URL(request.url).searchParams.get("state") ?? undefined) });
    }
    const id = typeof body.id === "string" && body.id && body.id.length <= 128 ? body.id : null;
    if (!id) return bad("name the hold's id");
    if (path.endsWith("/release")) return json(await state.hub.holdRelease(id, { redacted: body.redacted === true, by: token.member }));
    const reason = typeof body.reason === "string" ? body.reason.trim() : "";
    if (!reason || reason.length > 280) return bad("give a reason for refusing the message, in at most 280 characters");
    return json(state.hub.holdRefuse(id, reason, token.member));
  } catch (error) {
    if (!(error instanceof RelayError)) throw error;
    if (path === "/v1/dashboard/holds" && error.code === "not_found") return json({ holds: [] });
    const status = error.code === "not_found" ? 404 : error.code === "invalid_params" ? 400 : error.code === "unavailable" ? 503 : 409;
    return json({ error: error.code, message: error.message, data: { code: error.code } }, status);
  }
}
/**
 * `GET /v1/admin/stats?weeks=N` with the admin secret: the hosted relay's operator numbers over this server's accounts, each account an org
 * and each member a user; counts and account names only
 */
function adminStats(request: Request): Response {
  const header = request.headers.get("authorization") ?? "";
  if (!header.startsWith("Bearer ")) return Response.json({ error: "unauthorized" }, { status: 401 });
  const digest = (text: string) => new Bun.CryptoHasher("sha256").update(text).digest();
  if (!timingSafeEqual(digest(header.slice(7)), digest(process.env.SCP_CONFORMANCE_ADMIN!))) return Response.json({ error: "forbidden" }, { status: 403 });
  if (request.method !== "GET") return Response.json({ error: "method_not_allowed" }, { status: 405 });
  const raw = new URL(request.url).searchParams.get("weeks");
  const weeks = raw === null ? 6 : Number(raw);
  if ((raw !== null && !/^\d+$/.test(raw)) || weeks < 1 || weeks > STATS_WEEKS_MAX) return Response.json({ error: "invalid_request" }, { status: 400 });
  const now = Date.now();
  const since = weekStart(weekOf(now) - weeks + 1);
  const day = (ms: number | null) => (ms === null ? null : new Date(ms).toISOString().slice(0, 10));
  const rows = credentials.query("SELECT account, member, device, revoked, expires_at, created_at FROM tokens").all() as {
    account: string;
    member: string;
    device: number;
    revoked: number;
    expires_at: number | null;
    created_at: number | null;
  }[];
  const live = (r: (typeof rows)[number]) => !r.revoked && (r.expires_at === null || r.expires_at > now);
  const first = (keys: string[], key: (r: (typeof rows)[number]) => string) =>
    new Map(keys.map((k) => [k, Math.min(...rows.filter((r) => key(r) === k).map((r) => r.created_at ?? now))]));
  const names = [...new Set(rows.map((r) => r.account))].sort();
  const created = first(names, (r) => r.account);
  const users = first([...new Set(rows.map((r) => r.member))], (r) => r.member);
  const memberships = new Set(rows.map((r) => `${r.account}\n${r.member}`));
  const hubs = names.map((name) => {
    try {
      return { judge: judgeOn(name), ...account(name).hub.stats(since) };
    } catch {
      return { error: "hub failed" };
    }
  });
  const summed = sumHubStats(hubs, since, now);
  const weekly = summed.weekly.map((w) => {
    const week = weekOf(Date.parse(w.start));
    const added = (at: number | null) => at !== null && weekOf(at) === week;
    return {
      week: w.week,
      start: w.start,
      orgs: [...created.values()].filter(added).length,
      users: [...users.values()].filter(added).length,
      devices: rows.filter((r) => r.device && added(r.created_at)).length,
      messages: w.messages,
      local_messages: w.local_messages,
    };
  });
  const devices = rows.filter((r) => r.device);
  const apiTokens = rows.filter((r) => !r.device);
  return Response.json(
    {
      generated_at: new Date(now).toISOString(),
      weeks,
      since: day(since),
      totals: {
        orgs: names.length,
        users: users.size,
        memberships: memberships.size,
        devices: {
          live: devices.filter(live).length,
          revoked: devices.filter((r) => r.revoked).length,
          expired: devices.filter((r) => !r.revoked && !live(r)).length,
        },
        api_tokens: { live: apiTokens.filter(live).length, revoked: apiTokens.filter((r) => r.revoked).length },
        hub: summed.hub,
      },
      weekly,
      orgs: names.map((name, i) => {
        const own = rows.filter((r) => r.account === name);
        return {
          handle: name,
          created: day(created.get(name)!),
          created_week: isoWeek(weekStart(weekOf(created.get(name)!))),
          members: new Set(own.map((r) => r.member)).size,
          devices: own.filter((r) => r.device && live(r)).length,
          api_tokens: own.filter((r) => !r.device && live(r)).length,
          last_device_use: null,
          hub: hubs[i],
        };
      }),
    },
    { headers: { "cache-control": "no-store" } },
  );
}
const [hostname, port] = values.listen!.split(":");
const server = Bun.serve<Data>({
  hostname: hostname!,
  port: Number(port),
  idleTimeout: 65,
  async fetch(request, srv) {
    const path = new URL(request.url).pathname;
    const judging = path === "/v1/dashboard/judge" || path === "/v1/dashboard/holds" || /^\/v1\/dashboard\/holds\/(release|refuse)$/.test(path);
    if (judging || ["session", "overview", "topics", "graph", "events"].some((route) => path === `/v1/dashboard/${route}`)) {
      const headers = new Headers({ "cache-control": "no-store", vary: "origin" });
      const origin = request.headers.get("origin");
      if (origin && values["cors-origin"]?.includes(origin)) {
        headers.set("access-control-allow-origin", origin);
        headers.set("access-control-allow-headers", "authorization, content-type");
        headers.set(
          "access-control-allow-methods",
          path === "/v1/dashboard/judge" || path.startsWith("/v1/dashboard/holds/") ? "GET, POST, OPTIONS" : "GET, OPTIONS",
        );
        headers.set("access-control-max-age", "600");
      }
      const json = (value: unknown, status = 200) => Response.json(value, { status, headers });
      if (request.method === "OPTIONS") return new Response(null, { status: 204, headers });
      const token = authenticate(request);
      if (token instanceof Response) return json({ error: "unauthorized" }, 401);
      const state = account(token.account);
      if (judging) return judgeRoute(request, path, token, state, json);
      if (path.endsWith("/session")) {
        const members = credentials.query("SELECT member AS id, member AS name FROM members WHERE account = ? AND role IS NOT NULL").all(token.account);
        const counts = credentials
          .query("SELECT device, COUNT(*) AS n FROM tokens WHERE account = ? AND revoked = 0 AND (expires_at IS NULL OR expires_at > ?) GROUP BY device")
          .all(token.account, Date.now()) as { device: number; n: number }[];
        return json({
          org: { handle: token.account, name: token.account },
          member: { id: token.member, name: token.member, role: token.role },
          members,
          devices: counts.find((c) => c.device)?.n ?? 0,
          tokens: counts.find((c) => !c.device)?.n ?? 0,
          scoped: !token.device,
        });
      }
      const query = new URL(request.url).searchParams;
      const historic = ["1", "true"].includes(query.get("historic") ?? "");
      if (path.endsWith("/overview")) return json(state.hub.overview(20, { historic }));
      if (path.endsWith("/topics")) return json({ topics: state.hub.topicBoard() });
      if (path.endsWith("/graph")) {
        const raw = query.get("minutes");
        const number = raw === null ? 15 : Number(raw);
        return json(state.hub.graph(Number.isFinite(number) ? Math.min(60, Math.max(1, Math.floor(number))) : 15, { historic }));
      }
      if (request.headers.get("upgrade")?.toLowerCase() === "websocket") {
        if (
          srv.upgrade(request, {
            headers,
            data: { account: token.account, grant: grant(token), dashboard: true, objectives: query.get("obj") === "1" && !!token.device },
          })
        )
          return;
        return json({ error: "invalid_request" }, 400);
      }
      headers.set("content-type", "text/event-stream");
      let cleanup = () => {};
      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          const send = (event: unknown) => controller.enqueue(new TextEncoder().encode(`data: ${JSON.stringify(event)}\n\n`));
          const unsubscribe = subscribe(token.account, send);
          const heartbeat = setInterval(() => controller.enqueue(new TextEncoder().encode(": heartbeat\n\n")), 25000);
          const revalidate = setInterval(() => {
            if (authenticate(request) instanceof Response) {
              cleanup();
              controller.close();
            }
          }, limits.revalidateMs ?? 300000);
          cleanup = () => {
            unsubscribe();
            clearInterval(heartbeat);
            clearInterval(revalidate);
          };
          send({ type: "hello", at: new Date().toISOString() });
        },
        cancel() {
          cleanup();
        },
      });
      return new Response(stream, { headers });
    }
    if (path === "/health") return Response.json({ ok: true, service: "scp-relay" });
    if (path === "/v1/admin/stats") return adminStats(request);
    if (path === "/v1/rollout")
      return Response.json(
        { ...ROLLOUT_DEFAULTS, ...(stopping ? { poll_s: 2 } : {}), id: instance, state: stopping ? "updating" : "done" },
        { headers: { "cache-control": `public, max-age=${ROLLOUT_CACHE_S}` } },
      );
    if (path === "/_admin" && request.method === "POST") {
      if (request.headers.get("authorization") !== `Bearer ${process.env.SCP_CONFORMANCE_ADMIN}`)
        return Response.json({ error: "unauthorized" }, { status: 401 });
      const body = (await request.json()) as MintOptions &
        ContactOptions & {
          fixture: ReviewFixture;
          role: HubRole | null;
          action: string;
          op: ContactOp;
          account: string;
          peer: string;
          member: string;
          credentialId: string;
          userCode: string;
        };
      if (body.action === "revoke") {
        credentials.query("UPDATE tokens SET revoked = 1 WHERE id = ?").run(body.credentialId);
        const owner = credentials.query("SELECT account FROM tokens WHERE id = ?").get(body.credentialId) as { account: string } | null;
        if (owner) accounts.get(owner.account)?.hub.revoke({ tokenId: body.credentialId });
        return Response.json({ revoked: true });
      }
      if (body.action === "contact") {
        try {
          const opts: ContactOptions = {};
          for (const key of ["allow", "dir", "limits"] as const) if (body[key] !== undefined) Object.assign(opts, { [key]: body[key] });
          const result = changeContact(body.op, body.account, body.peer, opts);
          for (const name of [body.account, body.peer]) await accounts.get(name)?.hub.xprune();
          return Response.json(result);
        } catch {
          return Response.json({ error: "conflict" }, { status: 409 });
        }
      }
      if (body.action === "approve" && RESERVED_ACCOUNTS.includes(body.account)) return Response.json({ error: "invalid" }, { status: 400 });
      if (body.action === "approve" || body.action === "deny") {
        credentials
          .query("UPDATE devices SET state = ?, account = ?, member = ? WHERE user_code = ? AND state = 'pending' AND expires_at > ?")
          .run(
            body.action === "approve" ? "approved" : "denied",
            body.account ?? null,
            body.member ?? null,
            body.userCode.toUpperCase().replaceAll("-", ""),
            Date.now(),
          );
        return Response.json({ ok: true });
      }
      if (!/^[a-z0-9][a-z0-9-]{0,31}$/.test(body.account) || RESERVED_ACCOUNTS.includes(body.account))
        return Response.json({ error: "invalid" }, { status: 400 });
      if (body.action === "membership") {
        const updated = credentials
          .query("UPDATE members SET since = CASE WHEN role IS NULL THEN MAX(since + 1, ?) ELSE since END, role = ? WHERE account = ? AND member = ?")
          .run(Date.now(), body.role, body.account, body.member);
        return Response.json({ ok: !!updated.changes }, { status: updated.changes ? 200 : 404 });
      }
      if (body.action === "seed-review") {
        const seeded = seedReviewFixture(account(body.account).db, body.fixture);
        return Response.json({ ok: !!seeded.changes }, { status: seeded.changes ? 200 : 404 });
      }
      return Response.json(mint(body.account, body.member, body));
    }
    if (["/v1/device/code", "/v1/device/token"].includes(path) && request.method === "POST") {
      const error = (code: string) => Response.json({ error: code, error_description: code }, { status: 400 });
      let body: { label?: string; device_code?: string };
      try {
        const text = await request.text();
        if (text && !request.headers.get("content-type")?.toLowerCase().startsWith("application/json")) return error("invalid_request");
        body = text ? JSON.parse(text) : {};
        if (!body || typeof body !== "object" || Array.isArray(body)) return error("invalid_request");
      } catch {
        return error("invalid_request");
      }
      if (path === "/v1/device/code") {
        const label = body.label === undefined || body.label === "" ? "cli" : body.label;
        if (typeof label !== "string" || !/^[a-z0-9][a-z0-9-]{0,31}$/.test(label)) return error("invalid_request");
        const deviceCode = crypto.randomUUID();
        const user = crypto.randomUUID().replaceAll("-", "").slice(0, 8).toUpperCase();
        credentials.query("INSERT INTO devices VALUES (?, ?, ?, ?, NULL, 'pending', NULL, NULL)").run(sha256Hex(deviceCode), user, label, Date.now() + 900000);
        const shown = `${user.slice(0, 4)}-${user.slice(4)}`;
        const uri = `${new URL(request.url).origin}/device`;
        return Response.json({
          device_code: deviceCode,
          user_code: shown,
          verification_uri: uri,
          verification_uri_complete: `${uri}?code=${shown}`,
          expires_in: 900,
          interval: 5,
        });
      }
      const hash = sha256Hex(typeof body.device_code === "string" ? body.device_code : "");
      const code = credentials.query("SELECT * FROM devices WHERE hash = ?").get(hash) as {
        state: string;
        expires_at: number;
        last_poll_at: number | null;
        account: string;
        member: string;
        label: string;
      } | null;
      if (!code || code.state === "redeemed") return error("invalid_grant");
      if (code.state === "denied") return error("access_denied");
      if (code.expires_at <= Date.now()) return error("expired_token");
      const slow = code.last_poll_at !== null && Date.now() - code.last_poll_at < 5000;
      credentials.query("UPDATE devices SET last_poll_at = ? WHERE hash = ?").run(Date.now(), hash);
      if (slow) return error("slow_down");
      if (code.state === "pending") return error("authorization_pending");
      const result = mint(code.account, code.member, { device: true, name: code.label });
      credentials.query("UPDATE devices SET state = 'redeemed' WHERE hash = ?").run(hash);
      return Response.json({
        access_token: result.token,
        token_type: "Bearer",
        credential_id: result.credentialId,
        org: code.account,
        email: null,
        label: code.label,
        relay: new URL(request.url).origin,
      });
    }
    if (!["/mcp", "/v1/whoami", "/v1/relay/ws", "/v1/relay/rpc"].includes(path)) return Response.json({ error: "not_found" }, { status: 404 });
    const token = authenticate(request);
    if (token instanceof Response) return token;
    if (path === "/v1/whoami")
      return Response.json({
        kind: token.device ? "device" : "token",
        org: token.account,
        email: null,
        role: token.role,
        label: token.name,
        ambient: !token.device,
        endpoint_labels: token.device ? {} : { token: token.name },
        expires_at: token.expires_at === null ? null : new Date(token.expires_at).toISOString(),
      });
    const state = account(token.account);
    if (path === "/mcp") {
      const result = await state.hub.mcp(grant(token), {
        method: request.method,
        session: request.headers.get("mcp-session-id"),
        client: "mcp-remote",
        body: await request.json().catch(() => null),
      });
      return new Response(result.body === null ? null : JSON.stringify(result.body), { status: result.status, headers: result.headers });
    }
    if (path === "/v1/relay/ws") {
      if (request.headers.get("upgrade")?.toLowerCase() !== "websocket")
        return Response.json({ error: "upgrade_required", message: "The hub is a WebSocket." }, { status: 426 });
      if (state.hub.full()) return Response.json({ error: "too_many_sockets" }, { status: 429 });
      if (stopping) return Response.json({ error: "unavailable" }, { status: 503 });
      if (srv.upgrade(request, { data: { account: token.account, grant: grant(token) } })) return;
      return Response.json({ error: "upgrade_required", message: "The hub is a WebSocket." }, { status: 426 });
    }
    if (request.method !== "POST") return Response.json({ error: "method_not_allowed", message: "POST a JSON-RPC request." }, { status: 405 });
    const parsed = parseFrame(await request.text());
    if ("refusal" in parsed) return Response.json(parsed.refusal);
    return Response.json(await state.hub.batch(grant(token), parsed.value));
  },
  websocket: {
    maxPayloadLength: Number.isFinite(frameBytes) && frameBytes > 0 ? frameBytes + (1 << 20) : 2 ** 31 - 1,
    open(ws) {
      if (ws.data.dashboard) {
        ws.send(JSON.stringify({ type: "hello", at: new Date().toISOString() }));
        const unsubscribe = subscribe(ws.data.account, (event) => ws.send(JSON.stringify(event)));
        const { account, grant } = ws.data;
        const listener: NonNullable<HubDeps["objDashboard"]> = (frame, sees, render) => {
          const member = credentials.query("SELECT role FROM members WHERE account = ? AND member = ?").get(account, grant.actorId) as { role: HubRole | null };
          if (!member?.role) return false;
          const reader = { member: `mb_${grant.actorId}`, role: member.role };
          if (!sees(reader)) return false;
          ws.send(JSON.stringify(render ? render(reader) : frame));
          return true;
        };
        if (ws.data.objectives) {
          if (!objectiveListeners.has(account)) objectiveListeners.set(account, new Set());
          objectiveListeners.get(account)!.add(listener);
        }
        const timer = setInterval(() => {
          const token = credentials.query("SELECT * FROM tokens WHERE id = ?").get(ws.data.grant.tokenId) as Token | null;
          if (!token || token.revoked || (token.expires_at !== null && token.expires_at <= Date.now())) ws.close(4003, "unauthorized");
        }, limits.revalidateMs ?? 300000);
        ws.data.unsubscribe = () => {
          unsubscribe();
          objectiveListeners.get(account)?.delete(listener);
          clearInterval(timer);
        };
        return;
      }
      const socket: HubSocket = {
        conn: RelayHub.connection(ws.data.grant),
        send: (text) => void ws.send(text),
        close: (code, reason) => ws.close(code, reason),
      };
      ws.data.socket = socket;
      account(ws.data.account).sockets.set(ws, socket);
      if (stopping) account(ws.data.account).hub.drain({ id: instance });
    },
    async message(ws, message) {
      if (ws.data.dashboard) {
        if (String(message) === "ping") ws.send("pong");
        return;
      }
      await account(ws.data.account).hub.message(ws.data.socket!, message);
    },
    close(ws) {
      if (ws.data.dashboard) {
        ws.data.unsubscribe?.();
        return;
      }
      const state = account(ws.data.account);
      state.sockets.delete(ws);
      state.hub.closed(ws.data.socket!);
    },
  },
});
async function stop() {
  if (stopping) return;
  stopping = true;
  for (const state of accounts.values()) state.hub.drain({ id: instance });
  await Bun.sleep(100);
  await server.stop(true);
  for (const state of accounts.values()) state.db.close();
  credentials.close();
}
process.once("SIGTERM", () => void stop());
process.once("SIGINT", () => void stop());
console.log(JSON.stringify({ event: "listening", url: `http://${hostname}:${server.port}` }));
