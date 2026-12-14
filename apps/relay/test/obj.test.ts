import { Database } from "bun:sqlite";
import { afterAll, beforeAll, describe, expect, mock, setDefaultTimeout, test } from "bun:test";
import { type HubConn, RelayHub } from "@scp-dev/hub";
import { join } from "node:path";
import { Browser, type Relay, startRelay } from "./harness";

setDefaultTimeout(30_000);
let relay: Relay;

/** a deployed build in small: content-hashed files and the manifest that names them */
async function appDir(extra: [string, string][] = []): Promise<string> {
  const { mkdtempSync, mkdirSync, writeFileSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const dir = mkdtempSync(join(tmpdir(), "obj-assets-"));
  for (const [path, body] of [
    ["objectives.k3f9a2.js", "console.log('objectives app')"],
    ["objectives.p8q1r7.css", "body{}"],
    ["manifest.json", JSON.stringify({ js: "objectives.k3f9a2.js", css: "objectives.p8q1r7.css" })],
    ...extra,
  ] as const) {
    mkdirSync(join(dir, path, ".."), { recursive: true });
    writeFileSync(join(dir, path), body);
  }
  return dir;
}

beforeAll(async () => {
  relay = await startRelay({
    entry: join(import.meta.dir, "worker/obj-entry.ts"),
    assets: await appDir(),
    bindings: { CORS_ORIGINS: "https://app.example.test" },
  });
});

afterAll(async () => {
  await relay?.dispose();
});

async function member(email: string, org: string) {
  const b = new Browser(relay);
  await b.signIn(email);
  await b.get("/orgs");
  expect((await b.post("/orgs", { handle: org, name: org })).status).toBe(303);
  const page = await b.get(`/orgs/${org}/objectives/decisions`);
  expect(page.status).toBe(200);
  const html = await page.text();
  const csrf = /data-csrf="([^"]+)"/.exec(html)![1]!;
  const cookie = [...b.jar].map(([k, v]) => `${k}=${encodeURIComponent(v)}`).join("; ");
  return { b, html, csrf, cookie };
}

describe("objectives on the hosted relay", () => {
  test("a member gets the app shell, configured for the org", async () => {
    const { html } = await member("obj-owner@example.com", "objco");
    expect(html).toContain('data-base="/orgs/objco/objectives"');
    expect(html).toContain('data-events="/orgs/objco/events"');
    expect(html).toContain('data-org="objco"');
    expect(html).toContain('src="/objectives/objectives.k3f9a2.js"');
    expect(html).toContain('href="/objectives/objectives.p8q1r7.css"');
  });

  test("a non-member gets no shell", async () => {
    const stranger = new Browser(relay);
    await stranger.signIn("obj-stranger@example.com");
    expect((await stranger.get("/orgs/objco/objectives")).status).toBe(404);
  });

  test("bootstrap and rpc reach the org's hub as the member, with CSRF and origin checked on POST", async () => {
    const { csrf, cookie } = await member("obj-two@example.com", "objtwo");
    const boot = await relay.fetch("/v1/obj/bootstrap?org=objtwo", { headers: { cookie } });
    expect(boot.status).toBe(200);
    const b = (await boot.json()) as { route: string; org: string; caller: { member: string; role: string; scoped: boolean; name: string } };
    expect(b.route).toBe("/obj/bootstrap");
    expect(b.org).toBe("objtwo");
    expect(b.caller).toMatchObject({ role: "owner", scoped: false, name: "obj-two@example.com" });
    expect(b.caller.member).toMatch(/^mb_/);
    const call = { jsonrpc: "2.0", id: 1, method: "obj_items", params: {} };
    const post = (headers: Record<string, string>) =>
      relay.fetch("/v1/obj/rpc?org=objtwo", {
        method: "POST",
        headers: { cookie, "content-type": "application/json", origin: relay.origin, ...headers },
        body: JSON.stringify([call]),
      });
    expect((await post({})).status).toBe(403);
    expect((await post({ "x-csrf-token": csrf, origin: "https://evil.example" })).status).toBe(403);
    const ok = await post({ "x-csrf-token": csrf });
    expect(ok.status).toBe(200);
    expect(((await ok.json()) as { body: unknown }).body).toEqual([call]);
  });

  test("a page whose CSRF token a sign-in elsewhere made stale reads the current one from its session route", async () => {
    const { html, csrf } = await member("obj-again@example.com", "objagain");
    expect(html).toContain('data-session="/v1/session"');
    const again = new Browser(relay);
    await again.signIn("obj-again@example.com");
    const cookie = [...again.jar].map(([k, v]) => `${k}=${encodeURIComponent(v)}`).join("; ");
    const post = (token: string) =>
      relay.fetch("/v1/obj/rpc?org=objagain", {
        method: "POST",
        headers: { cookie, "content-type": "application/json", origin: relay.origin, "x-csrf-token": token },
        body: JSON.stringify([{ jsonrpc: "2.0", id: 1, method: "obj_items", params: {} }]),
      });
    const stale = await post(csrf);
    expect(stale.status).toBe(403);
    expect(((await stale.json()) as { error: string }).error).toBe("bad_csrf");
    const session = await relay.fetch("/v1/session", { headers: { cookie, "sec-fetch-site": "same-origin" } });
    expect(session.status).toBe(200);
    expect(session.headers.get("cache-control")).toBe("no-store");
    const fresh = ((await session.json()) as { csrf: string }).csrf;
    expect(fresh).not.toBe(csrf);
    expect((await post(fresh)).status).toBe(200);
    expect((await relay.fetch("/v1/session", { headers: { cookie, origin: "https://evil.example" } })).status).toBe(403);
    expect((await relay.fetch("/v1/session", { headers: { cookie, "sec-fetch-site": "cross-site" } })).status).toBe(403);
    expect((await relay.fetch("/v1/session", { headers: { "sec-fetch-site": "same-origin" } })).status).toBe(401);
  });

  test("a preflight from a configured origin is answered, and the call gets its CORS headers", async () => {
    for (const [origin, allowed] of [
      ["https://app.example.test", true],
      ["https://other.example.test", false],
    ] as const) {
      const pre = await relay.fetch("/v1/obj/rpc", {
        method: "OPTIONS",
        headers: { origin, "access-control-request-method": "POST", "access-control-request-headers": "authorization, content-type" },
      });
      expect(pre.status).toBe(204);
      expect(pre.headers.get("access-control-allow-origin")).toBe(allowed ? origin : null);
      expect(pre.headers.get("access-control-allow-credentials")).toBeNull();
      if (allowed) expect(pre.headers.get("access-control-allow-headers")).toBe("authorization, content-type");
    }
    const { cookie } = await member("obj-cors@example.com", "objcors");
    const boot = await relay.fetch("/v1/obj/bootstrap?org=objcors", { headers: { cookie, origin: "https://app.example.test" } });
    expect(boot.status).toBe(200);
    expect(boot.headers.get("access-control-allow-origin")).toBe("https://app.example.test");
    const refused = await relay.fetch("/v1/obj/rpc", {
      method: "POST",
      headers: { origin: "https://app.example.test", "content-type": "application/json" },
      body: "{}",
    });
    expect(refused.status).toBe(401);
    expect(refused.headers.get("access-control-allow-origin")).toBe("https://app.example.test");
  });

  test("a call right after a refused POST, whose body the relay never read, still gets through", async () => {
    const { csrf, cookie } = await member("obj-refused@example.com", "objrefused");
    const post = (headers: Record<string, string>) =>
      relay.fetch("/v1/obj/rpc?org=objrefused", {
        method: "POST",
        headers: { cookie, "content-type": "application/json", origin: relay.origin, ...headers },
        body: "[]",
      });
    for (let i = 0; i < 100; i++) {
      const refused = await post({});
      const ok = await post({ "x-csrf-token": csrf });
      expect(refused.status).toBe(403);
      expect(((await refused.json()) as { error: string }).error).toBe("bad_csrf");
      expect(ok.status).toBe(200);
      expect(((await ok.json()) as { body: unknown }).body).toEqual([]);
    }
  });

  test("another org's objectives are not found, and signed-out calls are refused", async () => {
    const { cookie } = await member("obj-three@example.com", "objthree");
    expect((await relay.fetch("/v1/obj/bootstrap?org=objtwo", { headers: { cookie } })).status).toBe(404);
    expect((await relay.fetch("/v1/obj/bootstrap?org=objthree")).status).toBe(401);
    expect((await relay.fetch("/v1/obj/bootstrap", { headers: { cookie } })).status).toBe(400);
    expect((await relay.fetch("/v1/obj/rpc?org=objthree", { headers: { cookie } })).status).toBe(404);
  });

  test("a hub without objectives answers unavailable", async () => {
    const { cookie } = await member("nohub@example.com", "nohub");
    const res = await relay.fetch("/v1/obj/bootstrap?org=nohub", { headers: { cookie } });
    expect(res.status).toBe(503);
    expect(((await res.json()) as { error: string }).error).toBe("unavailable");
  });

  test("assets need the ASSETS binding and stay inside the app's files", async () => {
    expect((await relay.fetch("/objectives/objectives.js")).status).toBe(404);
    expect((await relay.fetch("/objectives/manifest.json")).status).toBe(404);
    expect((await relay.fetch("/objectives/../wrangler.jsonc")).status).toBe(404);
  });

  test("an oversized batch is refused", async () => {
    const { csrf, cookie } = await member("obj-big@example.com", "objbig");
    const big = JSON.stringify([{ jsonrpc: "2.0", id: 1, method: "obj_items", params: { pad: "x".repeat(2 * 1024 * 1024 + 10) } }]);
    const res = await relay.fetch("/v1/obj/rpc?org=objbig", {
      method: "POST",
      headers: { cookie, "content-type": "application/json", origin: relay.origin, "x-csrf-token": csrf },
      body: big,
    });
    expect(res.status).toBe(413);
  });
});

describe("the objectives assets binding", () => {
  let withAssets: Relay;
  let dir: string;

  beforeAll(async () => {
    dir = await appDir([
      ["index.html", "<p>shadow index</p>"],
      ["health", "shadow health"],
      ["sign-in", "shadow sign-in"],
      ["app.css", "shadow css"],
      ["v1/rollout", "shadow rollout"],
      ["v1/obj/bootstrap", "shadow bootstrap"],
      ["orgs/index.html", "shadow orgs"],
    ]);
    withAssets = await startRelay({ entry: join(import.meta.dir, "worker/obj-entry.ts"), assets: dir });
  });

  afterAll(async () => {
    await withAssets?.dispose();
  });

  test("serves the app's files under /objectives only", async () => {
    const js = await withAssets.fetch("/objectives/objectives.k3f9a2.js");
    expect(js.status).toBe(200);
    expect(js.headers.get("cache-control")).toBe("public, max-age=31536000, immutable");
    expect(await js.text()).toBe("console.log('objectives app')");
    expect((await withAssets.fetch("/objectives/objectives.js")).status).toBe(404);
    expect((await withAssets.fetch("/objectives/index.html")).status).toBe(404);
  });

  test("never shadows the Worker's own routes", async () => {
    const health = await withAssets.fetch("/health");
    expect(((await health.json()) as { service: string }).service).toBe("scp-relay");
    const rollout = await withAssets.fetch("/v1/rollout");
    expect(await rollout.text()).not.toContain("shadow");
    const signIn = await withAssets.fetch("/sign-in");
    expect(await signIn.text()).not.toContain("shadow");
    expect((await withAssets.fetch("/app.css")).headers.get("content-type")).toContain("text/css");
    expect(await (await withAssets.fetch("/app.css")).text()).not.toContain("shadow");
    expect((await withAssets.fetch("/v1/obj/bootstrap?org=none")).status).toBe(401);
    const root = await withAssets.fetch("/");
    expect(root.status).toBe(303);
    expect((await withAssets.fetch("/orgs")).status).toBe(303);
  });
});

test("the hosted hub restores chat extensions from the attachment and private chat sources from SQL", async () => {
  mock.module("cloudflare:workers", () => ({
    DurableObject: class {
      constructor(
        public ctx: DurableObjectState,
        public env: unknown,
      ) {}
    },
  }));
  const path = "../src/hub/object";
  const { OrgHub } = (await import(path)) as {
    OrgHub: new (ctx: unknown, env: unknown) => { webSocketMessage(ws: unknown, message: string): Promise<void> };
  };
  const db = new Database(":memory:");
  let attachment: HubConn = RelayHub.connection({
    tokenId: "tok",
    actorId: "ana",
    userId: "user",
    expiresAt: Date.now() + 60_000,
    scoped: false,
    role: "owner",
  });
  const call = async (method: string, params: object) => {
    let reply = "";
    const ws = {
      deserializeAttachment: () => structuredClone(attachment),
      serializeAttachment: (conn: HubConn) => {
        attachment = structuredClone(conn);
      },
      send: (text: string) => {
        reply = text;
      },
    };
    const ctx = {
      storage: {
        get: (key: string) => (key === "hub:org" ? "ada" : false),
        getAlarm: () => 0,
        sql: { exec: (q: string, ...args: (string | number | null)[]) => ({ toArray: () => db.query(q).all(...args) }) },
        transactionSync: (fn: () => unknown) => db.transaction(fn)(),
      },
      getTags: () => ["hub"],
      getWebSockets: (tag: string) => (tag === "hub" ? [ws] : []),
    };
    const hub = new OrgHub(ctx, {});
    await hub.webSocketMessage(ws, JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }));
    return JSON.parse(reply);
  };
  const hello = await call("hello", { protocol: "scp/1", machine: "desk", bridge: true, objectives: true, chat_sync: true, chat_sources: true });
  const params = { chats: [{ chat: "chat_abcdef", endpoint: "chat-abcdef" }] };
  expect(hello.result.chat_sync).toBe(true);
  expect(hello.result.chat_sources).toBe(true);
  const chat_source = { rev: "ad".repeat(16), harness: "claude", modes: ["fork"] };
  const agent = { address: "local/agent", kind: "agent", incarnation: "holder.0", chat_source };
  expect(await call("mirror", { endpoints: [agent] })).toMatchObject({ result: { changed: 1 } });
  expect(attachment.chatSources).toBe(true);
  expect(JSON.stringify(attachment)).not.toContain(chat_source.rev);
  expect(await call("obj_chat_sync", params)).toMatchObject({ result: { states: ["unknown"] } });
  expect(db.query("SELECT link, report FROM hub_chat_sources").all()).toEqual([{ link: attachment.id, report: JSON.stringify(chat_source) }]);
  expect(await call("mirror", { endpoints: [{ ...agent, chat_source: false }] })).toMatchObject({ error: { data: { code: "invalid_params" } } });
  const negotiated = attachment;
  attachment = { ...negotiated };
  delete attachment.grantBinding;
  expect(await call("obj_chat_sync", params)).toMatchObject({ error: { data: { code: "method_not_found" } } });
  attachment = { ...negotiated };
  delete attachment.chatSync;
  expect(await call("obj_chat_sync", params)).toMatchObject({ error: { data: { code: "method_not_found" } } });
  db.close();
});
