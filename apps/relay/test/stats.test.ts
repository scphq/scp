import { afterAll, beforeAll, describe, expect, setDefaultTimeout, test } from "bun:test";
import { join } from "node:path";
import { PROTOCOL } from "@scp-dev/core";
import { type Relay, startRelay } from "./harness";

setDefaultTimeout(30_000);

const SECRET = "stats-test-secret";
const DAY = 86_400_000;
const BODY = "classified launch window is tuesday";
let relay: Relay;
const tokens: Record<string, string> = {};

const sha256 = (text: string) => new Bun.CryptoHasher("sha256").update(text).digest("hex");

type Week = { week: string; start: string; orgs: number; users: number; devices: number; messages: number; local_messages: number };
type HubNumbers = {
  judge: boolean;
  endpoints: Record<string, number>;
  active: Record<string, number>;
  machines: Record<string, number>;
  messages: { total: number; local: number; since: string | null; weekly: { week: string; start: string; messages: number; local: number }[] };
  deliveries: { pending: number };
};
type Stats = {
  generated_at: string;
  weeks: number;
  since: string;
  totals: Record<string, unknown> & { hub: Record<string, number> };
  weekly: Week[];
  orgs: {
    handle: string;
    created: string;
    members: number;
    devices: number;
    api_tokens: number;
    last_device_use: string | null;
    hub: HubNumbers | { error: string };
  }[];
};

const stats = (query = "", init: RequestInit = { headers: { authorization: `Bearer ${SECRET}` } }) => relay.fetch(`/v1/admin/stats${query}`, init);

async function rpc(org: string, calls: { method: string; params?: object }[]): Promise<{ result?: unknown; error?: { message: string } }[]> {
  const res = await relay.fetch("/v1/relay/rpc", {
    method: "POST",
    headers: { authorization: `Bearer ${tokens[org]}`, "content-type": "application/json" },
    body: JSON.stringify(calls.map((call, i) => ({ jsonrpc: "2.0", id: i + 1, ...call }))),
  });
  expect(res.status).toBe(200);
  return (await res.json()) as { result?: unknown; error?: { message: string } }[];
}

const hello = (handle: string) => ({ method: "hello", params: { protocol: PROTOCOL, machine: "ci", claim: { handle } } });

beforeAll(async () => {
  relay = await startRelay({ bindings: { ROLLOUT_SECRET: SECRET }, entry: join(import.meta.dir, "worker/stats-entry.ts") });
  const db = await relay.mf.getD1Database("DB");
  const now = Date.now();
  const run = (sql: string, ...values: unknown[]) =>
    db
      .prepare(sql)
      .bind(...values)
      .run();
  await run("INSERT INTO users (id, email, created_at) VALUES (?, ?, ?)", "u1", "first.owner@stats.test", now);
  await run("INSERT INTO users (id, email, created_at) VALUES (?, ?, ?)", "u2", "second.member@stats.test", now - 7 * DAY);
  await run("INSERT INTO users (id, email, created_at) VALUES (?, ?, ?)", "u3", "early.user@stats.test", now - 60 * DAY);
  for (const [id, handle, by, at] of [
    ["o1", "statco", "u1", now],
    ["o2", "quietco", "u2", now - 7 * DAY],
    ["o3", "brokenco", "u1", now],
    ["o4", "slowco", "u1", now],
  ] as const)
    await run("INSERT INTO orgs (id, handle, name, created_by, created_at) VALUES (?, ?, ?, ?, ?)", id, handle, `${handle} Incorporated`, by, at);
  for (const [org, user, role] of [
    ["o1", "u1", "owner"],
    ["o1", "u2", "member"],
    ["o2", "u2", "owner"],
    ["o3", "u1", "owner"],
    ["o4", "u1", "owner"],
  ] as const)
    await run("INSERT INTO memberships (org_id, user_id, role, created_at) VALUES (?, ?, ?, ?)", org, user, role, now);
  const device = (id: string, user: string, org: string, at: number, extra: { used?: number; expires?: number; revoked?: number }) =>
    run(
      "INSERT INTO device_credentials (id, token_hash, prefix, last4, user_id, org_id, label, created_at, last_used_at, expires_at, revoked_at) VALUES (?, ?, 'scp_d_xxxx', 'xxxx', ?, ?, 'laptop', ?, ?, ?, ?)",
      id,
      sha256(id),
      user,
      org,
      at,
      extra.used ?? null,
      extra.expires ?? null,
      extra.revoked ?? null,
    );
  await device("dev_1", "u1", "o1", now, { used: now - 3_600_000 });
  await device("dev_2", "u2", "o1", now, { revoked: now });
  await device("dev_3", "u2", "o2", now - 7 * DAY, { expires: now - 1 });
  for (const [id, org, handle, revoked] of [
    ["tok_1", "o1", "statco", null],
    ["tok_2", "o3", "brokenco", null],
    ["tok_3", "o4", "slowco", null],
    ["tok_4", "o2", "quietco", now],
  ] as const) {
    const token = `scp_t_${crypto.randomUUID().replaceAll("-", "")}${"a".repeat(11)}`;
    tokens[handle] = token;
    await run(
      "INSERT INTO api_tokens (id, token_hash, prefix, last4, name, org_id, created_by, created_at, revoked_at) VALUES (?, ?, ?, ?, 'ci', ?, 'u1', ?, ?)",
      id,
      sha256(token),
      token.slice(0, 10),
      token.slice(-4),
      org,
      now,
      revoked,
    );
  }
  expect((await rpc("statco", [hello("peer")]))[0]!.error).toBeUndefined();
  const [, sent] = await rpc("statco", [hello("lead"), { method: "send", params: { to: "ci/peer", body: BODY } }]);
  expect(sent!.error).toBeUndefined();
  await rpc("brokenco", [hello("lead")]);
  await rpc("slowco", [hello("lead")]);
}, 30_000);

afterAll(async () => {
  await relay?.dispose();
});

describe("operator stats", () => {
  test("only the operator secret as a bearer reads them, and only by GET", async () => {
    expect((await stats("", {})).status).toBe(401);
    expect((await stats("", { headers: { authorization: SECRET } })).status).toBe(401);
    expect((await stats("", { headers: { authorization: `Basic ${SECRET}` } })).status).toBe(401);
    const wrong = await stats("", { headers: { authorization: `Bearer ${SECRET}x` } });
    expect(wrong.status).toBe(403);
    expect(await wrong.json()).toMatchObject({ error: "forbidden" });
    expect((await stats("", { headers: { authorization: `Bearer ${tokens.statco}` } })).status).toBe(403);
    expect((await stats("", { method: "POST", headers: { authorization: `Bearer ${SECRET}` } })).status).toBe(405);
    for (const weeks of ["0", "27", "2.5", "-1", "six"]) expect((await stats(`?weeks=${weeks}`)).status).toBe(400);
    const ok = await stats("?weeks=26");
    expect(ok.status).toBe(200);
    expect(ok.headers.get("cache-control")).toBe("no-store");
    expect(((await ok.json()) as Stats).weekly).toHaveLength(26);
  });

  test("without a secret configured the route is not found", async () => {
    const bare = await startRelay();
    try {
      const res = await bare.fetch("/v1/admin/stats", { headers: { authorization: "Bearer " } });
      expect(res.status).toBe(404);
    } finally {
      await bare.dispose();
    }
  });

  test("counts match the seeded orgs, and an org whose hub fails or stalls reports its own error", async () => {
    const started = Date.now();
    const res = await stats();
    expect(res.status).toBe(200);
    expect(Date.now() - started).toBeLessThan(7_500);
    const text = await res.text();
    const body = JSON.parse(text) as Stats;
    expect(body.weeks).toBe(6);
    expect(body.weekly).toHaveLength(6);
    expect(body.totals).toMatchObject({
      orgs: 4,
      users: 3,
      memberships: 5,
      devices: { live: 1, revoked: 1, expired: 1 },
      api_tokens: { live: 3, revoked: 1 },
    });
    expect(body.totals.hub).toMatchObject({ endpoints: 2, agents: 2, machines: 1, bridges: 0, messages: 1, local_messages: 0, errors: 2, judged_orgs: 0 });
    const [last, previous] = [body.weekly.at(-1)!, body.weekly.at(-2)!];
    expect(last).toMatchObject({ orgs: 3, users: 1, devices: 2, messages: 1 });
    expect(previous).toMatchObject({ orgs: 1, users: 1, devices: 1, messages: 0 });
    expect(body.weekly.slice(0, -2).every((w) => !w.orgs && !w.users && !w.devices && !w.messages)).toBe(true);

    const org = (handle: string) => body.orgs.find((o) => o.handle === handle)!;
    expect(body.orgs.map((o) => o.handle)).toEqual(["quietco", "statco", "brokenco", "slowco"]);
    expect(org("statco")).toMatchObject({ members: 2, devices: 1, api_tokens: 1 });
    expect(org("statco").last_device_use).not.toBeNull();
    expect(org("statco").hub).toMatchObject({
      judge: false,
      endpoints: { total: 2, agent: 2, human: 0, system: 0 },
      active: { d1: 2, d7: 2, d42: 2 },
      machines: { total: 1, bridges: 0, online: 0, revoked: 0 },
      messages: { total: 1, local: 0 },
    });
    expect((org("statco").hub as HubNumbers).deliveries.pending).toBe(1);
    expect(org("quietco")).toMatchObject({ members: 1, devices: 0, api_tokens: 0, last_device_use: null });
    expect(org("quietco").hub).toMatchObject({ endpoints: { total: 0 }, messages: { total: 0, since: null } });
    expect(org("brokenco").hub).toEqual({ error: "hub failed" });
    expect(org("slowco").hub).toEqual({ error: "timeout" });

    for (const secret of [BODY, "classified", "@stats.test", "Incorporated", "u1", "dev_1", "tok_1", "scp_t_", "scp_d_", "peer", "lead", "ci/", SECRET])
      expect(text).not.toContain(secret);
  });
});
