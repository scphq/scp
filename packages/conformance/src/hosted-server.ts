// The hosted relay (apps/relay) in workerd through Miniflare, with Durable Object SQLite, D1 and its own lifted limits, behind the
// contract's listening line and an `/_admin` route on a second port that writes D1 as the hosted console would.
import { mkdirSync, readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import type { Readable } from "node:stream";
import { parseArgs } from "node:util";
import { RESERVED_ACCOUNTS } from "@scp-dev/core";
import { parseReviewSeed, reviewSeedUrl } from "./objectives/review-seed";

const relay = resolve(import.meta.dir, "../../../apps/relay");
type D1 = {
  prepare(sql: string): {
    bind(...values: unknown[]): { run(): Promise<unknown>; first<T>(): Promise<T | null> };
    run(): Promise<unknown>;
    first<T>(): Promise<T | null>;
  };
};
type Stub = { fetch(url: string, init: RequestInit): Promise<Response> };
type Miniflare = {
  ready: Promise<URL>;
  getD1Database(name: string): Promise<D1>;
  getDurableObjectNamespace(name: string): Promise<{ idFromName(name: string): unknown; get(id: unknown): Stub }>;
  dispose(): Promise<void>;
};
const { Miniflare } = (await import(Bun.resolveSync("miniflare", relay))) as { Miniflare: new (options: Record<string, unknown>) => Miniflare };

const { values } = parseArgs({
  args: Bun.argv.slice(2),
  options: { listen: { type: "string" }, dir: { type: "string" }, limit: { type: "string", multiple: true }, wake: { type: "string", multiple: true } },
});
if (!values.listen || !values.dir) throw new Error("usage: hosted-server.ts --listen host:port --dir <dir> [--limit name=value]...");
const [host = "127.0.0.1", portText = "0"] = values.listen.split(":");
const dir = values.dir;
mkdirSync(dir, { recursive: true });
if (values.wake?.length) throw new Error("the hosted relay takes no wake options");
const secret = process.env.SCP_CONFORMANCE_ADMIN;
if (!secret) throw new Error("SCP_CONFORMANCE_ADMIN is required");

const limits: Record<string, number | null> = {};
for (const entry of values.limit ?? []) {
  const [key, value] = entry.split("=") as [string, string];
  limits[key] = value === "Infinity" ? null : Number(value);
}

const judgeEnv = Object.fromEntries(
  ["JUDGE_MODEL", "JUDGE_PROVIDER", "JUDGE_BASE_URL", "JUDGE_API_KEY", "OPENROUTER_API_KEY", "SCP_TEST_HOOKS", "SCP_TEST_HOST_WRITE_FAILS"].flatMap((key) =>
    process.env[key] ? [[key, process.env[key]]] : [],
  ),
);

const reviewSeeds = judgeEnv.SCP_TEST_HOOKS === "1" && judgeEnv.SCP_TEST_HOST_WRITE_FAILS === "refuse-review-write";
const out = await Bun.build({
  entrypoints: [join(relay, reviewSeeds ? "test/worker/review-seed-entry.ts" : "src/index.ts")],
  target: "browser",
  format: "esm",
  conditions: ["bun"],
  external: ["cloudflare:workers"],
});
if (!out.success) throw new Error(out.logs.join("\n"));
const script = await out.outputs[0]!.text();

const options = {
  modules: true,
  script,
  host,
  compatibilityDate: "2026-06-01",
  compatibilityFlags: ["nodejs_compat", "global_fetch_strictly_public"],
  kvNamespaces: ["OAUTH_KV"],
  d1Databases: { DB: "scp-conformance" },
  durableObjects: { HUB: { className: "OrgHub", useSQLite: true } },
  defaultPersistRoot: dir,
  kvPersist: join(dir, "kv"),
  d1Persist: join(dir, "d1"),
  durableObjectsPersist: join(dir, "do"),
  bindings: {
    MAILER: "log",
    MAIL_FROM: "login@scp.test",
    SESSION_SECRET: "conformance-session-secret",
    ROLLOUT_SECRET: secret,
    TURNSTILE_SITE_KEY: "1x00000000000000000000AA",
    TURNSTILE_SECRET: "1x0000000000000000000000000000000AA",
    ...(Object.keys(limits).length ? { SCP_LIMITS: JSON.stringify(limits) } : {}),
    ...judgeEnv,
  },
  // the Worker's fetches go out through this process, so a judge model stub on loopback answers under global_fetch_strictly_public
  ...(judgeEnv.JUDGE_BASE_URL ? { outboundService: (request: Request) => fetch(request) } : {}),
};

async function start(requested: number) {
  const ports: number[] = [];
  for (;;) {
    let port = requested;
    if (!port) {
      const probe = Bun.serve({ hostname: host, port: 0, fetch: () => new Response() });
      port = probe.port!;
      await probe.stop(true);
    }
    ports.push(port);
    const origin = `http://${host}:${port}`;
    // workerd reports bind failures on stderr even when ready rejects with a generic runtime error.
    let diagnostic: string | undefined = "";
    const mf = new Miniflare({
      ...options,
      port,
      bindings: { ...options.bindings, RELAY_ORIGIN: origin },
      handleRuntimeStdio(stdout: Readable, stderr: Readable) {
        stdout.pipe(process.stdout, { end: false });
        stderr.on("data", (chunk: Buffer) => {
          if (diagnostic !== undefined) diagnostic += chunk.toString();
          process.stderr.write(chunk);
        });
      },
    });
    try {
      await mf.ready;
      diagnostic = undefined;
      return { mf, origin };
    } catch (error) {
      try {
        await mf.dispose();
      } catch {
        // Disposal can reject after failed initialization. Keep the startup error.
      }
      const code = (error as NodeJS.ErrnoException)?.code;
      const inUse = code === "ERR_ADDRESS_IN_USE" || code === "EADDRINUSE" || /EADDRINUSE|address already in use/i.test(`${error}\n${diagnostic}`);
      if (requested || !inUse) throw error;
      if (ports.length === 5) throw new Error(`hosted relay address in use after ${ports.length} attempts on ports ${ports.join(", ")}`, { cause: error });
    }
  }
}

const { mf, origin } = await start(Number(portText));
const db = await mf.getD1Database("DB");
await db.prepare("CREATE TABLE IF NOT EXISTS _conformance_migrations (name TEXT PRIMARY KEY)").run();
for (const file of readdirSync(join(relay, "migrations"))
  .filter((f) => f.endsWith(".sql"))
  .sort()) {
  if (await db.prepare("SELECT 1 FROM _conformance_migrations WHERE name = ?").bind(file).first()) continue;
  const sql = readFileSync(join(relay, "migrations", file), "utf8")
    .split("\n")
    .filter((l) => !l.startsWith("--"))
    .join("\n");
  for (const stmt of sql
    .split(";")
    .map((s) => s.replace(/\s+/g, " ").trim())
    .filter(Boolean))
    await db.prepare(stmt).run();
  await db.prepare("INSERT INTO _conformance_migrations (name) VALUES (?)").bind(file).run();
}

const sha256 = (text: string) => new Bun.CryptoHasher("sha256").update(text).digest("hex");
const b64url = (bytes: Uint8Array) => Buffer.from(bytes).toString("base64url");

async function mint(account: string, member: string, opts: { device?: boolean; name?: string | undefined; expiresIn?: number | undefined }) {
  const now = Date.now();
  const orgId = `org_${account}`;
  const userId = `user_${account}_${member}`;
  await db.prepare("INSERT OR IGNORE INTO users (id, email, created_at) VALUES (?, ?, ?)").bind(userId, `${member}@${account}.conformance`, now).run();
  await db
    .prepare("INSERT OR IGNORE INTO orgs (id, handle, name, created_by, created_at) VALUES (?, ?, ?, ?, ?)")
    .bind(orgId, account, account, userId, now)
    .run();
  const first = await db
    .prepare("SELECT user_id FROM memberships WHERE org_id = ? ORDER BY created_at, rowid LIMIT 1")
    .bind(orgId)
    .first<{ user_id: string }>();
  const role = !first || first.user_id === userId ? "owner" : "member";
  await db.prepare("INSERT OR IGNORE INTO memberships (org_id, user_id, role, created_at) VALUES (?, ?, ?, ?)").bind(orgId, userId, role, now).run();
  const prefix = opts.device ? "scp_d_" : "scp_t_";
  const token = prefix + b64url(crypto.getRandomValues(new Uint8Array(32)));
  const id = `${opts.device ? "dev" : "tok"}_${b64url(crypto.getRandomValues(new Uint8Array(12)))}`;
  const expires = opts.expiresIn === undefined ? null : now + opts.expiresIn * 1000;
  const name = opts.name ?? "cli";
  if (opts.device)
    await db
      .prepare(
        "INSERT INTO device_credentials (id, token_hash, prefix, last4, user_id, org_id, label, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
      )
      .bind(id, sha256(token), token.slice(0, prefix.length + 4), token.slice(-4), userId, orgId, name, now, expires)
      .run();
  else
    await db
      .prepare("INSERT INTO api_tokens (id, token_hash, prefix, last4, name, org_id, created_by, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")
      .bind(id, sha256(token), token.slice(0, prefix.length + 4), token.slice(-4), name, orgId, userId, now, expires)
      .run();
  return { token, credentialId: id };
}

async function revoke(credentialId: string) {
  const now = Date.now();
  let orgId: string | null = null;
  for (const table of ["device_credentials", "api_tokens"]) {
    const row = await db.prepare(`SELECT org_id FROM ${table} WHERE id = ?`).bind(credentialId).first<{ org_id: string }>();
    if (!row) continue;
    orgId = row.org_id;
    await db.prepare(`UPDATE ${table} SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL`).bind(now, credentialId).run();
  }
  if (!orgId) throw new Error(`no credential ${credentialId}`);
  const hub = await mf.getDurableObjectNamespace("HUB");
  const res = await hub.get(hub.idFromName(`hub:${orgId}`)).fetch("https://hub.internal/grant/revoke", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ tokenId: credentialId }),
  });
  await res.arrayBuffer();
}

async function device(action: "approve" | "deny", shown: string, account?: string, member?: string) {
  const now = Date.now();
  const userCode = shown.toUpperCase().replace(/[^A-Z]/g, "");
  if (action === "deny") {
    await db.prepare("UPDATE device_codes SET denied_at = ? WHERE user_code = ? AND approved_at IS NULL AND denied_at IS NULL").bind(now, userCode).run();
    return;
  }
  if (!account || !member) throw new Error("approve names an account and a member");
  const orgId = `org_${account}`;
  const userId = `user_${account}_${member}`;
  if (!(await db.prepare("SELECT 1 FROM memberships WHERE org_id = ? AND user_id = ?").bind(orgId, userId).first()))
    await mint(account, member, { device: true });
  await db
    .prepare(
      "UPDATE device_codes SET approved_by = ?, org_id = ?, approved_at = ? WHERE user_code = ? AND approved_at IS NULL AND denied_at IS NULL AND expires_at > ?",
    )
    .bind(userId, orgId, now, userCode, now)
    .run();
}

/** the console's judge toggle and hold review: D1 and the org's hub as the signed-in dashboard drives them */
async function judge(body: Record<string, unknown>): Promise<Response> {
  const orgId = `org_${String(body.account)}`;
  const ns = await mf.getDurableObjectNamespace("HUB");
  const hub = ns.get(ns.idFromName(`hub:${orgId}`));
  const call = (path: string, payload?: object) =>
    hub.fetch(
      `https://hub.internal${path}`,
      payload ? { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(payload) } : { method: "GET" },
    );
  if (body.action === "judge") {
    await db
      .prepare("UPDATE orgs SET judge_enabled = ? WHERE id = ?")
      .bind(body.enabled ? 1 : 0, orgId)
      .run();
    const res = await call("/judge", { enabled: body.enabled === true });
    return new Response(await res.text(), { status: res.status, headers: { "content-type": "application/json" } });
  }
  const res =
    body.action === "holds"
      ? await call(`/holds${body.state ? `?state=${encodeURIComponent(String(body.state))}` : ""}`)
      : await call(`/holds/${String(body.review)}`, { id: body.id, by: body.by, ...(body.reason === undefined ? {} : { reason: body.reason }) });
  return new Response(await res.text(), { status: res.status, headers: { "content-type": "application/json" } });
}

async function seedReview(body: Record<string, unknown>) {
  const { account } = body;
  const fixture = parseReviewSeed(body.fixture);
  if (
    Object.keys(body).length !== 3 ||
    !fixture ||
    typeof account !== "string" ||
    !/^[a-z0-9][a-z0-9-]{0,31}$/.test(account) ||
    RESERVED_ACCOUNTS.includes(account)
  )
    return Response.json({ error: "invalid" }, { status: 400 });
  const orgId = `org_${account}`;
  if (!(await db.prepare("SELECT 1 FROM orgs WHERE id = ? AND handle = ?").bind(orgId, account).first()))
    return Response.json({ error: "unknown account" }, { status: 404 });
  const ns = await mf.getDurableObjectNamespace("HUB");
  const hub = ns.get(ns.idFromName(`hub:${orgId}`));
  const res = await hub.fetch(reviewSeedUrl, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(fixture),
  });
  return new Response(await res.text(), { status: res.status, headers: { "content-type": "application/json" } });
}

const admin = Bun.serve({
  hostname: host,
  port: 0,
  async fetch(req) {
    if (new URL(req.url).pathname !== "/_admin" || req.method !== "POST") return new Response("not found", { status: 404 });
    if (req.headers.get("authorization") !== `Bearer ${secret}`) return new Response("unauthorized", { status: 401 });
    const body = (await req.json().catch(() => null)) as Record<string, unknown> | null;
    if (!body || typeof body !== "object" || Array.isArray(body)) return Response.json({ error: "invalid" }, { status: 400 });
    try {
      if (body.action === "seed-review" && reviewSeeds) return await seedReview(body);
      if (body.action === "mint" && RESERVED_ACCOUNTS.includes(String(body.account))) return Response.json({ error: "invalid" }, { status: 400 });
      if (body.action === "mint")
        return Response.json(
          await mint(String(body.account), String(body.member), {
            device: body.device === true,
            name: body.name as string | undefined,
            expiresIn: body.expiresIn as number | undefined,
          }),
        );
      if (body.action === "membership") {
        const org = `org_${body.account}`;
        const user = `user_${body.account}_${body.member}`;
        if (body.role === null) {
          await db.prepare("DELETE FROM memberships WHERE org_id = ? AND user_id = ?").bind(org, user).run();
        } else {
          await db
            .prepare(
              "INSERT INTO memberships (org_id, user_id, role, created_at) VALUES (?, ?, ?, ?) ON CONFLICT(org_id, user_id) DO UPDATE SET role = excluded.role",
            )
            .bind(org, user, body.role, Date.now())
            .run();
        }
        return Response.json({ ok: true });
      }
      if (body.action === "revoke") {
        await revoke(String(body.credentialId));
        return Response.json({ ok: true });
      }
      if (body.action === "approve" && RESERVED_ACCOUNTS.includes(String(body.account))) return Response.json({ error: "invalid" }, { status: 400 });
      if (body.action === "approve" || body.action === "deny") {
        await device(body.action, String(body.userCode), body.account as string | undefined, body.member as string | undefined);
        return Response.json({ ok: true });
      }
      if (body.action === "judge" || body.action === "holds" || body.action === "hold") return await judge(body);
      return Response.json({ error: "unsupported", message: `the hosted relay has no ${String(body.action)}` }, { status: 501 });
    } catch (error) {
      return Response.json({ error: "failed", message: String(error) }, { status: 500 });
    }
  },
});

console.log(JSON.stringify({ event: "listening", url: origin, admin: `http://${host}:${admin.port}` }));
const stop = async () => {
  admin.stop(true);
  await mf.dispose();
  process.exit(0);
};
process.on("SIGTERM", stop);
process.on("SIGINT", stop);
