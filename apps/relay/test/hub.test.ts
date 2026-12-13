import { afterAll, beforeAll, describe, expect, setDefaultTimeout, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { type Broker, RelayClient, startBroker } from "@scp-dev/broker";
import { type Envelope, PROTOCOL } from "@scp-dev/core";
import { bearer, Browser, type Relay, startRelay } from "./harness";

setDefaultTimeout(30_000);

let relay: Relay;
const cleanups: (() => Promise<void> | void)[] = [];

beforeAll(async () => {
  relay = await startRelay();
}, 30_000);

afterAll(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn();
  await relay?.dispose();
});

async function waitFor<T>(fn: () => T | Promise<T>, what: string, ms = 10_000): Promise<NonNullable<T>> {
  const deadline = Date.now() + ms;
  for (;;) {
    const value = await fn();
    if (value) return value as NonNullable<T>;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await Bun.sleep(50);
  }
}

/** the hidden fields of the page's POST form to `action` */
function formOf(page: string, action: string): Record<string, string> {
  const form = new RegExp(`<form[^>]*method="post" action="${action}"[^>]*>([\\s\\S]*?)</form>`).exec(page)?.[1];
  if (!form) throw new Error(`no form posting to ${action}`);
  return Object.fromEntries([...form.matchAll(/<input type="hidden" name="([^"]+)" value="([^"]*)">/g)].map((m) => [m[1]!, m[2]!]));
}

async function deviceLogin(browser: Browser, label: string, org?: string): Promise<string> {
  const start = (await (
    await relay.fetch("/v1/device/code", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ label }) })
  ).json()) as { device_code: string; verification_uri_complete: string };
  const link = new URL(start.verification_uri_complete);
  const page = await (await browser.get(link.pathname + link.search)).text();
  await browser.post("/device", { ...formOf(page, "/device"), ...(org ? { org } : {}), action: "approve" });
  const issued = await relay.fetch("/v1/device/token", { method: "POST", body: JSON.stringify({ device_code: start.device_code }) });
  return ((await issued.json()) as { access_token: string }).access_token;
}

async function machine(origin: string, name: string, token: string): Promise<Broker> {
  const root = mkdtempSync(join(tmpdir(), `scp-relay-${name}-`));
  const broker = await startBroker({
    dir: join(root, "state"),
    policyPath: join(root, "policy.json"),
    idleMs: 0,
    log: () => {},
    bridge: { url: origin, token, machine: name, backoff: { minMs: 50, maxMs: 200 } },
  });
  cleanups.push(() => rmSync(root, { recursive: true, force: true }));
  cleanups.push(() => broker.stop());
  await waitFor(() => broker.bridge!.status().connected, `${name}'s bridge`);
  return broker;
}

async function agent(broker: Broker, handle: string): Promise<RelayClient> {
  const client = await RelayClient.connect(broker.socket);
  cleanups.push(() => client.close());
  await client.hello({ claim: { handle, harness: "claude-code" } });
  return client;
}

type Grant = { tokenId: string; userId: string; actorId: string; expiresAt: number; scoped: boolean; role: string };
interface WorkerModules {
  authenticate(
    db: unknown,
    header: string,
  ): Promise<{ ok: true; grant: { orgId: string; userId: string; credentialId: string } } | { ok: false; reason: string }>;
  hubGrant(cred: unknown, now: number): Grant;
  grantValid(db: unknown, grant: Grant, now: number): Promise<boolean>;
  grantChecker(db: unknown, now: number): (grant: Grant) => Promise<boolean>;
}

/** Worker source, loaded by path so the test typecheck (Bun types) does not pull in the Workers types */
async function workerModules(): Promise<WorkerModules> {
  const paths = ["../src/credentials", "../src/hub/grant"];
  const [credentials, grant] = await Promise.all(paths.map((p) => import(p)));
  return { authenticate: credentials.authenticate, hubGrant: grant.hubGrant, grantValid: grant.grantValid, grantChecker: grant.grantChecker };
}

type Inbox = { messages: Envelope[] };
type Listed = { endpoints: { address: string; labels?: Record<string, string> }[] };

describe("org hub", () => {
  test("two members of one org, one on a device login and one on an API token, exchange messages and a reply through the hub", async () => {
    const owner = new Browser(relay);
    await owner.signIn("hub-owner@example.com");
    await owner.post("/orgs", { handle: "hubco" });
    await owner.get("/orgs/hubco");
    const since = relay.mails.length;
    await owner.post("/orgs/hubco/invites", { email: "hub-member@example.com", role: "member" });
    const invite = /\/invites\/([A-Za-z0-9_-]+)/.exec((await relay.mailTo("hub-member@example.com", since)).text)![1]!;
    const member = new Browser(relay);
    await member.signIn("hub-member@example.com");
    await member.get(`/invites/${invite}`);
    expect((await member.post("/invites/accept", { token: invite })).status).toBe(303);

    const device = await deviceLogin(owner, "laptop");
    await member.get("/orgs/hubco/tokens");
    const token = /scp_t_[A-Za-z0-9_-]{43}/.exec(await (await member.post("/orgs/hubco/tokens", { name: "nightly" })).text())![0];

    const origin = await relay.listening();
    const laptop = await machine(origin, "laptop", device);
    const runner = await machine(origin, "runner", token);
    const lead = await agent(laptop, "lead");
    const bot = await agent(runner, "bot");

    const listed = await waitFor(async () => {
      const { endpoints } = await lead.request<Listed>("list");
      return endpoints.find((e) => e.address.endsWith("/runner/bot")) ?? null;
    }, "runner/bot on the laptop");
    expect(listed.labels).toEqual({ token: "nightly" });

    const sent = await lead.request<{ id: string }>("send", { to: "hubco/runner/bot", body: "nightly build status?" });
    const got = await bot.request<Inbox>("inbox", { wait_s: 10 });
    expect(got.messages.map((m) => [m.id, m.body.text, m.from.machine])).toEqual([[sent.id, "nightly build status?", "laptop"]]);
    await bot.request("ack", { seqs: [got.messages[0]!.seq] });

    const asking = lead.request<{ reply?: Envelope }>("ask", { to: "hubco/runner/bot", body: "green?", wait_s: 20 });
    const request = (await bot.request<Inbox>("inbox", { wait_s: 10 })).messages[0]!;
    expect(request.kind).toBe("request");
    await bot.request("send", { to: request.from.address, kind: "reply", reply_to: request.id, body: "green" });
    const answered = await asking;
    expect(answered.reply?.body.text).toBe("green");
    expect(answered.reply?.from.address).toEndWith("/runner/bot");

    const rpc = await relay.fetch("/v1/relay/rpc", {
      method: "POST",
      headers: { ...(bearer(token).headers as Record<string, string>), "content-type": "application/json" },
      body: JSON.stringify([
        { jsonrpc: "2.0", id: 1, method: "hello", params: { protocol: PROTOCOL, observe: true } },
        { jsonrpc: "2.0", id: 2, method: "machines" },
      ]),
    });
    const [, machines] = (await rpc.json()) as [unknown, { result: unknown }];
    expect(machines.result).toMatchObject({
      machines: [
        { name: "laptop", online: true },
        { name: "runner", online: true },
      ],
    });
    for (const [body, id, message] of [
      [`{"jsonrpc":"2.0","id":9,"method":"whoami","params":{"x":${"[".repeat(126)}1${"]".repeat(126)}}}`, 9, "a request nests at most 127 deep"],
      [`{"jsonrpc":"2.0","id":"n","method":"whoami","params":{"estimate":1e309}}`, "n", "a number is out of range"],
    ] as const) {
      const refused = await relay.fetch("/v1/relay/rpc", {
        method: "POST",
        headers: { ...(bearer(token).headers as Record<string, string>), "content-type": "application/json" },
        body,
      });
      expect(await refused.json()).toEqual({ jsonrpc: "2.0", id, error: { code: -32602, message, data: { code: "invalid_params" } } });
    }

    const tokensPage = await (await member.get("/orgs/hubco/tokens")).text();
    const tokenId = /\/orgs\/hubco\/tokens\/(tok_[A-Za-z0-9_-]+)\/revoke/.exec(tokensPage)![1]!;
    expect((await member.post(`/orgs/hubco/tokens/${tokenId}/revoke`, {})).status).toBe(303);
    await waitFor(() => !runner.bridge!.status().connected, "the revoked bridge to close");
    expect(laptop.bridge!.status().connected).toBe(true);
  });

  test("revalidation holds while the credential and role hold, and fails once the member is removed", async () => {
    const { authenticate, grantValid, hubGrant } = await workerModules();
    const owner = new Browser(relay);
    await owner.signIn("reval-owner@example.com");
    await owner.post("/orgs", { handle: "reval" });
    await owner.get("/orgs/reval");
    const since = relay.mails.length;
    await owner.post("/orgs/reval/invites", { email: "reval-member@example.com", role: "member" });
    const invite = /\/invites\/([A-Za-z0-9_-]+)/.exec((await relay.mailTo("reval-member@example.com", since)).text)![1]!;
    const member = new Browser(relay);
    await member.signIn("reval-member@example.com");
    await member.get(`/invites/${invite}`);
    await member.post("/invites/accept", { token: invite });
    const device = await deviceLogin(member, "box");

    const db = await relay.mf.getD1Database("DB");
    const auth = await authenticate(db, `Bearer ${device}`);
    if (!auth.ok) throw new Error(auth.reason);
    const grant = hubGrant(auth.grant, Date.now());
    expect(grant).toMatchObject({ userId: auth.grant.orgId, actorId: auth.grant.userId, role: "member", scoped: false });
    expect(await grantValid(db, grant, Date.now())).toBe(true);
    expect(await grantValid(db, { ...grant, role: "admin" }, Date.now())).toBe(false);
    expect(await grantValid(db, grant, grant.expiresAt)).toBe(false);

    const orgPage = await (await owner.get("/orgs/reval/members")).text();
    const memberId = /\/orgs\/reval\/members\/(usr_[A-Za-z0-9_-]+)\/remove/.exec(orgPage)![1]!;
    expect(memberId).toBe(auth.grant.userId);
    await owner.post(`/orgs/reval/members/${memberId}/remove`, {});
    expect(await grantValid(db, grant, Date.now())).toBe(false);
  });

  test("revalidation finds a credential by its table, whatever its id looks like", async () => {
    const { authenticate, grantValid, hubGrant } = await workerModules();
    const owner = new Browser(relay);
    await owner.signIn("ids-owner@example.com");
    await owner.post("/orgs", { handle: "idsco" });
    await owner.get("/orgs/idsco");
    const device = await deviceLogin(owner, "desk");
    await owner.get("/orgs/idsco/tokens");
    const token = /scp_t_[A-Za-z0-9_-]{43}/.exec(await (await owner.post("/orgs/idsco/tokens", { name: "ci" })).text())![0];

    const db = await relay.mf.getD1Database("DB");
    for (const [secret, table, id] of [
      [device, "device_credentials", "legacy-device"],
      [token, "api_tokens", "legacy-token"],
    ] as const) {
      const before = await authenticate(db, `Bearer ${secret}`);
      if (!before.ok) throw new Error(before.reason);
      await db.prepare(`UPDATE ${table} SET id = ? WHERE id = ?`).bind(id, hubGrant(before.grant, Date.now()).tokenId).run();
      const auth = await authenticate(db, `Bearer ${secret}`);
      if (!auth.ok) throw new Error(auth.reason);
      const grant = hubGrant(auth.grant, Date.now());
      expect(grant.tokenId).toBe(id);
      expect(await grantValid(db, grant, Date.now())).toBe(true);
      expect(await grantValid(db, { ...grant, scoped: !grant.scoped }, Date.now())).toBe(false);
    }
  });

  test("the alarm's checks of many credentials share one D1 query per credential kind and agree with one-by-one checks", async () => {
    const { authenticate, grantChecker, grantValid, hubGrant } = await workerModules();
    const owner = new Browser(relay);
    await owner.signIn("batch-owner@example.com");
    await owner.post("/orgs", { handle: "batchco" });
    await owner.get("/orgs/batchco");
    const devices = [];
    for (let i = 0; i < 4; i++) devices.push(await deviceLogin(owner, `box-${i}`));
    await owner.get("/orgs/batchco/tokens");
    const token = /scp_t_[A-Za-z0-9_-]{43}/.exec(await (await owner.post("/orgs/batchco/tokens", { name: "ci" })).text())![0];
    const db = await relay.mf.getD1Database("DB");
    const grants: Grant[] = [];
    for (const secret of [...devices, token]) {
      const auth = await authenticate(db, `Bearer ${secret}`);
      if (!auth.ok) throw new Error(auth.reason);
      grants.push(hubGrant(auth.grant, Date.now()));
    }
    await db.prepare("UPDATE device_credentials SET revoked_at = ? WHERE id = ?").bind(Date.now(), grants[1]!.tokenId).run();
    grants.push({ ...grants[2]!, role: "admin" }, { ...grants[0]!, tokenId: "missing" });
    let queries = 0;
    const counted = new Proxy(db, {
      get(target, key) {
        if (key === "prepare")
          return (sql: string) => {
            queries++;
            return target.prepare(sql);
          };
        const value = Reflect.get(target, key);
        return typeof value === "function" ? value.bind(target) : value;
      },
    });
    const now = Date.now();
    const check = grantChecker(counted, now);
    const batched = await Promise.all(grants.map((g) => check(g)));
    expect(queries).toBe(2);
    expect(batched).toEqual(await Promise.all(grants.map((g) => grantValid(db, g, now))));
    expect(batched).toEqual([true, false, true, true, true, false, false]);
  });

  test("the hub refuses a missing or unknown bearer", async () => {
    const res = await relay.fetch("/v1/relay/rpc", { method: "POST", body: "{}" });
    expect(res.status).toBe(401);
    const bad = await relay.fetch("/v1/relay/rpc", { method: "POST", ...bearer("scp_t_nope"), body: "{}" });
    expect(bad.status).toBe(401);
  });

  test("a page of another site cannot reach the hub even with a credential, while a client that is not a browser and the relay's own page can", async () => {
    const owner = new Browser(relay);
    await owner.signIn("site-owner@example.com");
    await owner.post("/orgs", { handle: "siteco" });
    await owner.get("/orgs/siteco");
    await owner.get("/orgs/siteco/tokens");
    const token = /scp_t_[A-Za-z0-9_-]{43}/.exec(await (await owner.post("/orgs/siteco/tokens", { name: "site" })).text())![0];
    const auth = bearer(token).headers as Record<string, string>;
    const call = (headers: Record<string, string>) =>
      relay.fetch("/v1/relay/rpc", {
        method: "POST",
        headers: { ...auth, "content-type": "text/plain", ...headers },
        body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "hello", params: { protocol: PROTOCOL, observe: true } }),
      });
    for (const headers of [
      { origin: "https://evil.example.test" },
      { origin: "null" },
      { "sec-fetch-site": "cross-site" },
      { "sec-fetch-site": "same-site" },
    ]) {
      const refused = await call(headers);
      expect([refused.status, ((await refused.json()) as { error: string }).error]).toEqual([403, "bad_origin"]);
    }
    const socket = await relay.fetch("/v1/relay/ws", { headers: { ...auth, upgrade: "websocket", origin: "https://evil.example.test" } });
    expect(socket.status).toBe(403);
    for (const headers of [{}, { origin: relay.origin }, { "sec-fetch-site": "same-origin" }, { "sec-fetch-site": "none" }]) {
      const res = await call(headers);
      expect(res.status).toBe(200);
      expect(((await res.json()) as { result?: unknown }).result).toBeDefined();
    }
  });
});

describe("hub alarm", () => {
  test("the hosted alarm revalidates many credentials against D1 and closes only the revoked one", async () => {
    const fast = await startRelay({ bindings: { SCP_LIMITS: JSON.stringify({ revalidateMs: 500 }) } });
    try {
      const owner = new Browser(fast);
      await owner.signIn("alarm-owner@example.com");
      await owner.post("/orgs", { handle: "alarmco" });
      await owner.get("/orgs/alarmco");
      const origin = (await fast.listening()).replace(/^http/, "ws");
      const sockets: { ws: WebSocket; closed: number | null }[] = [];
      for (let i = 0; i < 4; i++) {
        const start = (await (
          await fast.fetch("/v1/device/code", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ label: `box-${i}` }) })
        ).json()) as { device_code: string; verification_uri_complete: string };
        const link = new URL(start.verification_uri_complete);
        const page = await (await owner.get(link.pathname + link.search)).text();
        await owner.post("/device", { ...formOf(page, "/device"), action: "approve" });
        const issued = await fast.fetch("/v1/device/token", { method: "POST", body: JSON.stringify({ device_code: start.device_code }) });
        const token = ((await issued.json()) as { access_token: string }).access_token;
        const ws = new WebSocket(`${origin}/v1/relay/ws`, { headers: { authorization: `Bearer ${token}` } } as never);
        const socket = { ws, closed: null as number | null };
        ws.addEventListener("close", (event) => {
          socket.closed = event.code;
        });
        await new Promise<void>((resolve) => ws.addEventListener("open", () => resolve()));
        const hello = new Promise<void>((resolve) => ws.addEventListener("message", () => resolve(), { once: true }));
        ws.send(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "hello", params: { protocol: PROTOCOL, machine: `box-${i}`, bridge: true } }));
        await hello;
        sockets.push(socket);
      }
      const db = await fast.mf.getD1Database("DB");
      const { results } = await db.prepare("SELECT id FROM device_credentials ORDER BY created_at").all<{ id: string }>();
      await db.prepare("UPDATE device_credentials SET revoked_at = ? WHERE id = ?").bind(Date.now(), results[1]!.id).run();
      await waitFor(() => sockets[1]!.closed !== null, "the revoked socket to close");
      expect(sockets[1]!.closed).toBe(1008);
      await Bun.sleep(1500);
      expect(sockets.map((s) => s.closed)).toEqual([null, 1008, null, null]);
      const checks = fast.logs.flatMap((line) => {
        const at = line.indexOf('{"event":"relay_revalidate"');
        return at < 0 ? [] : [JSON.parse(line.slice(at)) as { grants: number; queries: number }];
      });
      expect(checks.some((check) => check.grants === 4)).toBe(true);
      expect(checks.every((check) => check.queries === 1)).toBe(true);
      for (const s of sockets) s.ws.close();
    } finally {
      await fast.dispose();
    }
  });
});

describe("org overview", () => {
  test("a fresh org shows the onboarding commands, and its page loads the refresh script", async () => {
    const owner = new Browser(relay);
    await owner.signIn("fresh-owner@example.com");
    const created = await owner.post("/orgs", { handle: "freshco" });
    expect(created.headers.get("location")).toBe("/orgs/freshco");
    const page = await (await owner.follow(created)).text();
    expect(page).toContain("Connect your first machine");
    for (const cmd of ["npm i -g @scp-dev/cli", "swarm up", "swarm claude --name lead", "swarm up --token &lt;token&gt; --machine &lt;name&gt;"])
      expect(page).toContain(`data-copy="${cmd}"`);
    expect(page).toContain("SCP_TOKEN");
    expect(page).toContain('href="/orgs/freshco/tokens"');
    expect(page).toMatch(/<script src="\/app\.js\?v=[0-9a-z]+" defer><\/script>/);
    expect(page).toMatch(/<link rel="stylesheet" href="\/app\.css\?v=[0-9a-z]+">/);
    expect(page).toMatch(/data-live="\d+"/);

    const js = await relay.fetch("/app.js");
    expect(js.headers.get("content-type")).toStartWith("text/javascript");
    expect(await js.text()).toContain("[data-live]");
    expect((await owner.get("/orgs/freshco/members")).status).toBe(200);
    const stranger = new Browser(relay);
    await stranger.signIn("fresh-stranger@example.com");
    expect((await stranger.get("/orgs/freshco")).status).toBe(404);
  });

  test("every org tab renders for a member under one tab bar, old paths redirect, and strangers and signed-out visitors get no tab", async () => {
    const owner = new Browser(relay);
    await owner.signIn("tabs-owner@example.com");
    await owner.post("/orgs", { handle: "tabco" });
    await owner.post("/orgs/tabco/invites", { email: "tabs-member@example.com", role: "member" });
    const member = new Browser(relay);
    await member.signIn("tabs-member@example.com");
    const invite = /name="invite" value="([^"]+)"/.exec(await (await member.get("/orgs")).text())![1]!;
    await member.post("/invites/accept", { invite });

    const tabs: [string, string, string][] = [
      ["", "Overview", "Connect your first machine"],
      ["/activity", "Activity", "Recent activity"],
      ["/sessions", "Sessions", "Connect your first machine"],
      ["/graph", "Graph", 'data-graph data-full data-events="/orgs/tabco/events"'],
      ["/tokens", "Tokens and devices", "API tokens"],
      ["/members", "Members", "Relay judge"],
    ];
    for (const [path, label, marker] of tabs) {
      const res = await member.get(`/orgs/tabco${path}`);
      expect(res.status).toBe(200);
      const page = await res.text();
      expect(page).toContain(marker);
      expect(page).toContain(`<a href="/orgs/tabco${path}" aria-current="page">${label}</a>`);
      expect(page.match(/aria-current="page"/g)).toHaveLength(2);
      for (const [other] of tabs) expect(page).toContain(`href="/orgs/tabco${other}"`);
      expect(page).toContain('<body class="wide">');
    }
    expect(await (await member.get("/orgs/tabco/tokens")).text()).toContain("Machines");
    expect((await member.get("/orgs/tabco/graph/full")).status).toBe(200);

    for (const [old, to] of [
      ["overview", ""],
      ["agents", "/sessions"],
      ["devices", "/tokens"],
      ["machines", "/tokens"],
      ["settings", "/members"],
    ]) {
      const res = await member.get(`/orgs/tabco/${old}`);
      expect(res.status).toBe(303);
      expect(res.headers.get("location")).toBe(`/orgs/tabco${to}`);
    }
    expect((await member.get("/orgs/tabco/nope")).status).toBe(404);

    const stranger = new Browser(relay);
    await stranger.signIn("tabs-stranger@example.com");
    for (const [path] of tabs) expect((await stranger.get(`/orgs/tabco${path}`)).status).toBe(404);
    const anon = new Browser(relay);
    for (const [path] of tabs) {
      const res = await anon.get(`/orgs/tabco${path}`);
      expect(res.status).toBe(303);
      expect(res.headers.get("location")).toStartWith("/sign-in");
    }
  });

  test("the organizations list counts devices and live agents with their harnesses, and creating one is its own tab", async () => {
    const owner = new Browser(relay);
    await owner.signIn("list-owner@example.com");
    await owner.post("/orgs", { handle: "listco" });
    await owner.post("/orgs", { handle: "quietco" });
    const device = await deviceLogin(owner, "laptop", "listco");
    const laptop = await machine(await relay.listening(), "laptop", device);
    await agent(laptop, "lead");
    const list = await waitFor(async () => {
      const text = await (await owner.get("/orgs")).text();
      return /<a href="\/orgs\/listco">listco<\/a>[\s\S]*?<\/tr>/.exec(text)?.[0].includes('aria-label="claude-code"') ? text : null;
    }, "listco's agent on the list");
    const row = (h: string) => new RegExp(`<a href="/orgs/${h}">${h}</a>[\\s\\S]*?</tr>`).exec(list)![0];
    expect(list).toContain('<th class="end">Devices</th>');
    expect(row("listco")).toMatch(/<td class="mono end">1<\/td><td class="end agents-cell">[\s\S]*<span class="mono">1<\/span>/);
    expect(row("quietco")).toMatch(/<td class="mono end">0<\/td>/);
    expect(list).not.toContain('action="/orgs"');
    expect(list).toContain('<a href="/orgs" aria-current="page">Member of</a>');

    const form = await (await owner.get("/orgs/new")).text();
    expect(form).toContain('<a href="/orgs/new" aria-current="page">New organization</a>');
    expect(form).toContain('<form class="form" method="post" action="/orgs">');
    const taken = await owner.post("/orgs", { handle: "new" });
    expect(taken.status).toBe(409);
    expect(await taken.text()).toContain('value="new"');
  });

  test("bridged machines show with their agents, presence, status, token labels and recent activity", async () => {
    const owner = new Browser(relay);
    await owner.signIn("overview-owner@example.com");
    await owner.post("/orgs", { handle: "liveco" });
    const device = await deviceLogin(owner, "laptop");
    await owner.get("/orgs/liveco/tokens");
    const token = /scp_t_[A-Za-z0-9_-]{43}/.exec(await (await owner.post("/orgs/liveco/tokens", { name: "ambient" })).text())![0];

    const origin = await relay.listening();
    const laptop = await machine(origin, "laptop", device);
    const runner = await machine(origin, "runner", token);
    const lead = await agent(laptop, "lead");
    await agent(runner, "bot");
    await lead.request("status", { state: "working", note: "wiring the overview" });
    await lead.request("event", { kind: "tool", tool: "Bash", summary: "bun test" });
    await lead.request("title", { text: "overview page" });

    const page = await waitFor(async () => {
      const text = await (await owner.get("/orgs/liveco/sessions")).text();
      return text.includes("token=ambient") && text.includes("overview page") && text.includes("wiring the overview") ? text : null;
    }, "both machines on the sessions tab");
    expect(page).not.toContain("Connect your first machine");
    expect(page).toMatch(/<h3 class="mono">laptop<\/h3>[\s\S]*aria-label="claude-code"[\s\S]*<span class="mono">lead<\/span>[\s\S]*overview page/);
    expect(page).toMatch(/<h3 class="mono">runner<\/h3>[\s\S]*<span class="mono">bot<\/span>[\s\S]*<span class="tag">token=ambient<\/span>/);
    expect(page).toMatch(/<span class="role">working<\/span> <span class="small">wiring the overview<\/span>/);
    expect(page).toContain("2 machines, 2 online, 2 agents");
    expect(page).toContain('data-events="/orgs/liveco/events"');

    const feed = await waitFor(async () => {
      const text = await (await owner.get("/orgs/liveco/activity")).text();
      return text.includes("bun test") ? text : null;
    }, "the tool call on the activity tab");
    expect(feed).toMatch(/laptop\/lead[\s\S]*?Bash: bun test/);

    const overview = await (await owner.get("/orgs/liveco")).text();
    expect(overview).toMatch(/<p class="tile-label">Online<\/p><p class="tile-value">2<\/p>/);
    expect(overview).toMatch(/<p class="tile-label">Machines<\/p><p class="tile-value">2<\/p><p class="mini">2 online<\/p>/);
    expect(overview).toMatch(/<span class="mono">lead<\/span>[\s\S]*?<span class="role">working<\/span> wiring the overview/);
    expect(overview).toContain("1 device and 1 API token signed in");
    expect(overview).not.toContain("<table");
  });

  test("the overview carries a live graph of the agents with spawn and message edges, counts only, and its script", async () => {
    const owner = new Browser(relay);
    await owner.signIn("graph-owner@example.com");
    await owner.post("/orgs", { handle: "graphco" });
    const device = await deviceLogin(owner, "laptop");
    const origin = await relay.listening();
    const laptop = await machine(origin, "laptop", device);
    const desk = await machine(origin, "desk", device);
    const lead = await agent(laptop, "lead");
    await agent(desk, "review");
    await waitFor(async () => {
      const { endpoints } = await lead.request<{ endpoints: { address: string }[] }>("list");
      return endpoints.some((e) => e.address.endsWith("/desk/review"));
    }, "desk/review on the laptop");
    await lead.request("send", { to: "graphco/desk/review", body: "a private plan" });
    await lead.request("send", { to: "graphco/desk/review", body: "a second private plan" });

    type Edge = { kind: string; from: string; to: string; count?: number; last_at?: string };
    const data = await waitFor(async () => {
      const text = await (await owner.get("/orgs/graphco/graph")).text();
      const json = /<script type="application\/json" data-graph-data>([\s\S]*?)<\/script>/.exec(text)?.[1];
      const g = json
        ? (JSON.parse(json) as { machines: { name: string; identity: unknown }[]; nodes: { address: string; machine: string; label: string }[]; edges: Edge[] })
        : null;
      return g?.edges.some((e) => e.kind === "message" && e.count === 2) ? { text, g } : null;
    }, "a message edge on the graph");
    expect(data.text).toMatch(/<script src="\/graph\.js\?v=[a-z0-9]+" defer><\/script>/);
    expect(data.text).toMatch(/<link rel="stylesheet" href="\/graph\.css\?v=[a-z0-9]+">/);
    expect(data.text).toContain(`data-graph data-full data-events="/orgs/graphco/events"`);
    expect(data.text).toContain('<a href="/orgs/graphco/graph" aria-current="page">Graph</a>');
    expect(data.text).not.toContain("private plan");
    expect(data.g.nodes.find((n) => n.label === "lead")).toMatchObject({ machine: "laptop" });
    expect(data.g.machines.map((m) => [m.name, m.identity])).toEqual([
      ["desk", { name: "graph-owner", initials: "GO", tone: expect.any(Number) }],
      ["laptop", { name: "graph-owner", initials: "GO", tone: expect.any(Number) }],
    ]);
    expect(data.g.edges.find((e) => e.kind === "message")).toMatchObject({
      count: 2,
      from: expect.stringContaining("/laptop/lead"),
      to: expect.stringContaining("/desk/review"),
    });

    const js = await relay.fetch("/graph.js");
    expect(js.headers.get("content-type")).toStartWith("text/javascript");
    expect(await js.text()).toContain("[data-graph-data]");
    expect(await (await relay.fetch("/graph.css")).text()).toContain(".graph-svg");
  });

  test("the full-screen graph renders for members, and its event stream is a members-only same-origin socket of metadata, never a body", async () => {
    const owner = new Browser(relay);
    await owner.signIn("stream-owner@example.com");
    await owner.post("/orgs", { handle: "streamco" });
    const device = await deviceLogin(owner, "laptop");
    const origin = await relay.listening();
    const laptop = await machine(origin, "laptop", device);
    const desk = await machine(origin, "desk", device);
    const lead = await agent(laptop, "lead");
    await agent(desk, "review");
    await waitFor(async () => {
      const { endpoints } = await lead.request<{ endpoints: { address: string }[] }>("list");
      return endpoints.some((e) => e.address.endsWith("/desk/review"));
    }, "desk/review on the laptop");

    const page = await (await owner.get("/orgs/streamco/graph/full")).text();
    expect(page).toContain('<body class="bare">');
    expect(page).toContain('data-events="/orgs/streamco/events"');
    expect(page).toContain('href="/orgs/streamco/graph">Back to the dashboard</a>');
    expect(page).toMatch(/<script type="application\/json" data-graph-data>[\s\S]*streamco\/desk\/review/);
    expect(page).toMatch(/<script src="\/graph\.js\?v=[a-z0-9]+" defer><\/script>/);
    expect(await (await owner.get("/orgs/streamco/graph")).text()).toContain('href="/orgs/streamco/graph/full">Full screen</a>');

    const cookie = (b: Browser): string => [...b.jar].map(([k, v]) => `${k}=${encodeURIComponent(v)}`).join("; ");
    const open = (b: Browser | null, from = relay.origin) =>
      relay.fetch("/orgs/streamco/events", { headers: { upgrade: "websocket", origin: from, ...(b ? { cookie: cookie(b) } : {}) } });
    const stranger = new Browser(relay);
    await stranger.signIn("stream-stranger@example.com");
    expect((await open(null)).status).toBe(401);
    expect((await open(stranger)).status).toBe(404);
    expect((await open(owner, "https://evil.test")).status).toBe(403);
    expect((await relay.fetch("/orgs/streamco/events", { headers: { cookie: cookie(owner) } })).status).toBe(426);

    const res = (await open(owner)) as Response & { webSocket: WebSocket | null };
    expect(res.status).toBe(101);
    const ws = res.webSocket!;
    const frames: string[] = [];
    ws.addEventListener("message", (e) => frames.push(String(e.data)));
    (ws as unknown as { accept(): void }).accept();
    await waitFor(() => frames.some((f) => f.includes('"hello"')), "the stream's hello");
    await lead.request("send", { to: "streamco/desk/review", body: "a private plan" });
    const sent = await waitFor(() => frames.map((f) => JSON.parse(f)).find((f) => f.type === "message"), "a message event");
    expect(Object.keys(sent).sort()).toEqual(["at", "from", "kind", "to", "type"]);
    expect(sent).toMatchObject({ kind: "message", from: expect.stringContaining("/laptop/lead"), to: [expect.stringContaining("/desk/review")] });
    await lead.request("status", { state: "working", note: "a private note" });
    await laptop.stop();
    await waitFor(() => frames.map((f) => JSON.parse(f)).find((f) => f.type === "presence" && f.presence === "offline"), "the laptop going offline");
    for (const leak of ["private plan", "private note", "body"]) expect(frames.join("\n")).not.toContain(leak);
    ws.close();
  });
  test("a dashboard stream ends with the sign-in that opened it, and the standard event route serves the same stream", async () => {
    const owner = new Browser(relay);
    await owner.signIn("signout-owner@example.com");
    await owner.post("/orgs", { handle: "signoutco" });
    await owner.get("/orgs/signoutco");
    const cookie = [...owner.jar].map(([k, v]) => `${k}=${encodeURIComponent(v)}`).join("; ");
    let signingOut = false;
    const open = async (path: string) => {
      const res = (await relay.fetch(path, { headers: { upgrade: "websocket", origin: relay.origin, cookie } })) as Response & { webSocket: WebSocket | null };
      expect(res.status).toBe(101);
      const ws = res.webSocket!;
      const seen = { hello: false, closed: false, failure: "" };
      ws.addEventListener("message", (e) => {
        if (JSON.parse(String(e.data)).type === "hello") seen.hello = true;
      });
      ws.addEventListener("error", () => {
        seen.failure = `socket error on ${path}`;
      });
      ws.addEventListener("close", (e) => {
        if (!signingOut || e.code !== 4001) seen.failure = `${path} closed ${signingOut ? "during" : "before"} sign-out with ${e.code} ${e.reason}`;
        seen.closed = true;
      });
      const read = () => {
        if (seen.failure) throw new Error(seen.failure);
        return seen;
      };
      (ws as unknown as { accept(): void }).accept();
      await waitFor(() => read().hello, `the hello on ${path}`);
      return { path, read };
    };
    expect(
      (await relay.fetch("/v1/dashboard/events?org=signoutco&obj=1", { headers: { upgrade: "websocket", origin: "https://evil.test", cookie } })).status,
    ).toBe(403);
    expect((await relay.fetch("/v1/dashboard/events?org=signoutco&obj=1", { headers: { upgrade: "websocket", origin: relay.origin } })).status).toBe(401);
    const streams = [await open("/orgs/signoutco/events?obj=1"), await open("/v1/dashboard/events?org=signoutco&obj=1")];
    signingOut = true;
    expect((await owner.post("/sign-out", {})).status).toBe(303);
    // The hub closes both streams before sign-out replies. The whole test took at most ~6 s with four copies sharing half a CPU.
    await Promise.all(streams.map(({ path, read }) => waitFor(() => read().closed, `${path} to close on sign-out`, 15_000)));
  });

  test("a page of another site cannot open the dashboard stream or call objectives with a device credential", async () => {
    const owner = new Browser(relay);
    await owner.signIn("bearer-site@example.com");
    await owner.post("/orgs", { handle: "bearersite" });
    await owner.get("/orgs/bearersite");
    const auth = bearer(await deviceLogin(owner, "proxy")).headers as Record<string, string>;
    const rpc = (headers: Record<string, string>) =>
      relay.fetch("/v1/obj/rpc", {
        method: "POST",
        headers: { ...auth, "content-type": "application/json", ...headers },
        body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "obj_spaces", params: {} }),
      });
    for (const headers of [{ origin: "https://evil.example.test" }, { "sec-fetch-site": "cross-site" }]) {
      const stream = await relay.fetch("/v1/dashboard/events?obj=1", { headers: { ...auth, upgrade: "websocket", ...headers } });
      expect(stream.status).toBe(403);
      await stream.body?.cancel();
      const call = await rpc(headers);
      expect([call.status, ((await call.json()) as { error: string }).error]).toEqual([403, "bad_origin"]);
    }
    const stream = await relay.fetch("/v1/dashboard/events?obj=1", { headers: { ...auth, upgrade: "websocket" } });
    expect(stream.status).toBe(101);
    const ws = (stream as Response & { webSocket: WebSocket | null }).webSocket!;
    (ws as unknown as { accept(): void }).accept();
    ws.close();
    expect((await rpc({})).status).not.toBe(403);
  });

  test("an inbox mark reaches the member's open objectives streams without an event", async () => {
    const owner = new Browser(relay);
    await owner.signIn("inbox-owner@example.com");
    await owner.post("/orgs", { handle: "inboxco" });
    const page = await (await owner.get("/orgs/inboxco")).text();
    const csrf = /name="csrf" value="([^"]+)"/.exec(page)![1]!;
    const cookie = [...owner.jar].map(([k, v]) => `${k}=${encodeURIComponent(v)}`).join("; ");
    const rpc = async (method: string, params: Record<string, unknown>) => {
      const res = await relay.fetch("/v1/obj/rpc?org=inboxco", {
        method: "POST",
        headers: { cookie, origin: relay.origin, "content-type": "application/json", "x-csrf-token": csrf },
        body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
      });
      const out = (await res.json()) as { result?: unknown; error?: unknown };
      expect(out.error).toBeUndefined();
      return out.result;
    };
    await rpc("obj_space_create", { slug: "scp", key: "SCP" });
    const res = (await relay.fetch("/orgs/inboxco/events?obj=1", { headers: { upgrade: "websocket", origin: relay.origin, cookie } })) as Response & {
      webSocket: WebSocket | null;
    };
    const ws = res.webSocket!;
    const frames: { type: string; unread?: number }[] = [];
    ws.addEventListener("message", (e) => frames.push(JSON.parse(String(e.data))));
    (ws as unknown as { accept(): void }).accept();
    await waitFor(() => frames.some((f) => f.type === "hello"), "the hello");
    await rpc("obj_inbox_mark", { all: true, read: true });
    await waitFor(() => frames.find((f) => f.type === "obj_inbox" && f.unread === 0), "an obj_inbox frame");
    ws.close();
  });

  test("a batch entry after a wait runs no further once the device credential that sent it is revoked, the member staying", async () => {
    const owner = new Browser(relay);
    await owner.signIn("revoke-owner@example.com");
    await owner.post("/orgs", { handle: "revokeco" });
    await owner.get("/orgs/revokeco/tokens");
    const token = /scp_t_[A-Za-z0-9_-]{43}/.exec(await (await owner.post("/orgs/revokeco/tokens", { name: "box" })).text())![0];
    const impl = await agent(await machine(await relay.listening(), "box", token), "impl");
    type Answer = { result?: { id: string; title: string }; error?: { data?: { code?: string } } };
    const rpc = async (auth: Record<string, string>, body: unknown): Promise<unknown> =>
      (await relay.fetch("/v1/obj/rpc", { method: "POST", headers: { ...auth, "content-type": "application/json" }, body: JSON.stringify(body) })).json();
    const call = (auth: Record<string, string>, method: string, params: Record<string, unknown>) =>
      rpc(auth, { jsonrpc: "2.0", id: 1, method, params }) as Promise<Answer>;
    const dash = bearer(await deviceLogin(owner, "dash")).headers as Record<string, string>;
    expect((await call(dash, "obj_space_create", { slug: "priv", key: "PRIV" })).error).toBeUndefined();
    await waitFor(
      async () => !(await call(dash, "obj_space_member", { space: "revokeco/priv", principal: "revokeco/box/impl", role: "member" })).error,
      "the agent joining the space",
    );
    const item = (await call(dash, "obj_create", { space: "revokeco/priv", kind: "issue", title: "secret", agent: "revokeco/box/impl" })).result!;
    const batch = rpc(dash, [
      { jsonrpc: "2.0", id: 1, method: "obj_ask", params: { item: item.id, text: "A or B?", wait_s: 3 } },
      { jsonrpc: "2.0", id: 2, method: "obj_update", params: { item: item.id, set: { title: "taken" } } },
    ]) as Promise<Answer[]>;
    await waitFor(async () => (await impl.request<Inbox>("inbox", { wait_s: 1 })).messages.some((m) => m.body.text?.includes("A or B?")), "the ask");
    const device = /\/orgs\/revokeco\/devices\/([^/"]+)\/revoke/.exec(await (await owner.get("/orgs/revokeco/tokens")).text())![1]!;
    expect((await owner.post(`/orgs/revokeco/devices/${device}/revoke`, {})).status).toBe(303);
    const [, update] = await batch;
    expect(update!.error?.data?.code).toBe("unauthorized");
    const check = bearer(await deviceLogin(owner, "check")).headers as Record<string, string>;
    expect((await call(check, "obj_get", { item: item.id })).result?.title).toBe("secret");
  });

  test("a batch entry after a wait runs no further once the device credential that sent it expires", async () => {
    const owner = new Browser(relay);
    await owner.signIn("expire-owner@example.com");
    await owner.post("/orgs", { handle: "expireco" });
    await owner.get("/orgs/expireco/tokens");
    const token = /scp_t_[A-Za-z0-9_-]{43}/.exec(await (await owner.post("/orgs/expireco/tokens", { name: "box" })).text())![0];
    const impl = await agent(await machine(await relay.listening(), "box", token), "impl");
    type Answer = { result?: { id: string; title: string }; error?: { data?: { code?: string } } };
    const rpc = async (auth: Record<string, string>, body: unknown): Promise<unknown> =>
      (await relay.fetch("/v1/obj/rpc", { method: "POST", headers: { ...auth, "content-type": "application/json" }, body: JSON.stringify(body) })).json();
    const call = (auth: Record<string, string>, method: string, params: Record<string, unknown>) =>
      rpc(auth, { jsonrpc: "2.0", id: 1, method, params }) as Promise<Answer>;
    const secret = await deviceLogin(owner, "dash");
    const dash = bearer(secret).headers as Record<string, string>;
    expect((await call(dash, "obj_space_create", { slug: "priv", key: "PRIV" })).error).toBeUndefined();
    await waitFor(
      async () => !(await call(dash, "obj_space_member", { space: "expireco/priv", principal: "expireco/box/impl", role: "member" })).error,
      "the agent joining the space",
    );
    const item = (await call(dash, "obj_create", { space: "expireco/priv", kind: "issue", title: "secret", agent: "expireco/box/impl" })).result!;
    const { authenticate } = await workerModules();
    const db = await relay.mf.getD1Database("DB");
    const auth = await authenticate(db, `Bearer ${secret}`);
    if (!auth.ok) throw new Error(auth.reason);
    await db
      .prepare("UPDATE device_credentials SET expires_at = ? WHERE id = ?")
      .bind(Date.now() + 1_500, auth.grant.credentialId)
      .run();
    const batch = rpc(dash, [
      { jsonrpc: "2.0", id: 1, method: "obj_ask", params: { item: item.id, text: "A or B?", wait_s: 3 } },
      { jsonrpc: "2.0", id: 2, method: "obj_update", params: { item: item.id, set: { title: "taken" } } },
    ]) as Promise<Answer[]>;
    await waitFor(async () => (await impl.request<Inbox>("inbox", { wait_s: 1 })).messages.some((m) => m.body.text?.includes("A or B?")), "the ask");
    const [ask, update] = await batch;
    expect(ask!.error).toBeUndefined();
    expect(update!.error?.data?.code).toBe("unauthorized");
    const check = bearer(await deviceLogin(owner, "check")).headers as Record<string, string>;
    expect((await call(check, "obj_get", { item: item.id })).result?.title).toBe("secret");
  });

  test("an objectives call whose device credential is revoked while its body is still arriving reaches no hub", async () => {
    const { authenticate } = await workerModules();
    const path = "../src/obj";
    const { objApi } = (await import(path)) as { objApi(req: Request, env: unknown, url: URL): Promise<Response> };
    const owner = new Browser(relay);
    await owner.signIn("slow-owner@example.com");
    await owner.post("/orgs", { handle: "slowco" });
    await owner.get("/orgs/slowco");
    const secret = await deviceLogin(owner, "dash");
    const db = await relay.mf.getD1Database("DB");
    const auth = await authenticate(db, `Bearer ${secret}`);
    if (!auth.ok) throw new Error(auth.reason);
    let reached = 0;
    const env = {
      DB: db,
      HUB: {
        idFromName: (name: string) => name,
        get: () => ({
          fetch: async () => {
            reached++;
            return Response.json([]);
          },
        }),
      },
    };
    const body = new TextEncoder().encode(JSON.stringify([{ jsonrpc: "2.0", id: 1, method: "obj_list", params: {} }]));
    let reading!: () => void;
    const started = new Promise<void>((resolve) => {
      reading = resolve;
    });
    let release!: () => void;
    const released = new Promise<void>((resolve) => {
      release = resolve;
    });
    let sent = 0;
    const stream = new ReadableStream<Uint8Array>({
      async pull(controller) {
        if (sent === 0) {
          sent = 1;
          controller.enqueue(body.slice(0, 8));
          return;
        }
        reading();
        await released;
        controller.enqueue(body.slice(8));
        controller.close();
      },
    });
    const url = new URL("https://relay.example.test/v1/obj/rpc");
    const req = new Request(url.href, {
      method: "POST",
      headers: { authorization: `Bearer ${secret}`, "content-type": "application/json" },
      body: stream,
      duplex: "half",
    } as never);
    const answer = objApi(req, env, url).then(
      (res) => res.status,
      (e: { status?: number }) => e.status,
    );
    await started;
    await db.prepare("UPDATE device_credentials SET revoked_at = ? WHERE id = ?").bind(Date.now(), auth.grant.credentialId).run();
    release();
    expect(await answer).toBe(401);
    expect(reached).toBe(0);
  });

  test("objectives names the org's members as they stand at each call: one who joined and never called, and not one who left", async () => {
    const owner = new Browser(relay);
    await owner.signIn("dir-owner@example.com");
    await owner.post("/orgs", { handle: "dirco" });
    const page = await (await owner.get("/orgs/dirco")).text();
    const csrf = /name="csrf" value="([^"]+)"/.exec(page)![1]!;
    const cookie = [...owner.jar].map(([k, v]) => `${k}=${encodeURIComponent(v)}`).join("; ");
    const call = async (method: string, params: Record<string, unknown>) => {
      const res = await relay.fetch("/v1/obj/rpc?org=dirco", {
        method: "POST",
        headers: { cookie, origin: relay.origin, "content-type": "application/json", "x-csrf-token": csrf },
        body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
      });
      return (await res.json()) as { result?: Record<string, unknown>; error?: { data?: { code?: string } } };
    };
    expect((await call("obj_space_create", { slug: "team", key: "TEAM" })).error).toBeUndefined();
    const add = { space: "dirco/team", principal: "member:dir-member@example.com", role: "member" };
    expect((await call("obj_space_member", add)).error?.data?.code).toBe("not_found");
    const since = relay.mails.length;
    await owner.post("/orgs/dirco/invites", { email: "dir-member@example.com", role: "member" });
    const invite = /\/invites\/([A-Za-z0-9_-]+)/.exec((await relay.mailTo("dir-member@example.com", since)).text)![1]!;
    const member = new Browser(relay);
    await member.signIn("dir-member@example.com");
    await member.get(`/invites/${invite}`);
    await member.post("/invites/accept", { token: invite });
    const memberId = /\/orgs\/dirco\/members\/(usr_[A-Za-z0-9_-]+)\/remove/.exec(await (await owner.get("/orgs/dirco/members")).text())![1]!;
    expect((await call("obj_space_member", add)).error).toBeUndefined();
    const made = await call("obj_create", { space: "dirco/team", kind: "issue", title: "theirs", owner: `mb_${memberId}` });
    expect(made.result).toMatchObject({ owner: `mb_${memberId}` });
    await owner.post(`/orgs/dirco/members/${memberId}/remove`, {});
    expect((await call("obj_update", { item: "TEAM-1", set: { owner: "member:dir-member@example.com" } })).error?.data?.code).toBe("not_found");
    expect((await call("obj_create", { space: "dirco/team", kind: "issue", title: "gone", owner: `mb_${memberId}` })).error?.data?.code).toBe("not_found");
  });
});
