import { Database } from "bun:sqlite";
import { describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { forward, scenario, view } from "./scenarios";
import { enabled, targetNames } from "./targets";

type HubNumbers = {
  endpoints: Record<string, number>;
  machines: Record<string, number>;
  messages: { total: number; local: number; weekly: { messages: number; local: number }[] };
  deliveries: { pending: number };
};
type Stats = {
  weeks: number;
  totals: { orgs: number; users: number; memberships: number; devices: Record<string, number>; hub: Record<string, number> };
  weekly: { orgs: number; devices: number; messages: number; local_messages: number }[];
  orgs: { handle: string; members: number; devices: number; hub: HubNumbers | { error: string } }[];
};
const BODY = "the vault code is 4417";

describe.each(targetNames)("%s operator stats conformance", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  const options = name === "hosted" ? { timeout: 30000 } : {};
  test.skipIf(name !== "ts" && name !== "hosted")("the operator reads counts per org and week, and never a body, address or member", options, async () => {
    await scenario(name, async ({ target, bridge }) => {
      expect((await target.stats("", { headers: { authorization: "" } })).status).toBe(401);
      expect((await target.stats("", { headers: { authorization: "Bearer not-the-secret" } })).status).toBe(403);
      expect((await target.stats("?weeks=27")).status).toBe(400);

      const alpha = await bridge("acme", "alpha", [view("source"), view("helper")]);
      await bridge("acme", "beta", [view("impl")]);
      await forward(alpha, "beta/impl", { body: BODY });
      expect(
        await alpha.result("local_events", {
          events: [
            { kind: "message", at: Date.now(), from: "source", to: ["helper"] },
            { kind: "status", at: Date.now(), from: "source", to: ["helper"] },
          ],
        }),
      ).toEqual({ recorded: 2 });

      const res = await target.stats("?weeks=2");
      expect(res.status).toBe(200);
      expect(res.headers.get("cache-control")).toBe("no-store");
      const text = await res.text();
      const stats = JSON.parse(text) as Stats;
      expect(stats.weeks).toBe(2);
      expect(stats.weekly).toHaveLength(2);
      expect(stats.totals).toMatchObject({ orgs: 1, users: 1, memberships: 1, devices: { live: 1, revoked: 0 } });
      expect(stats.totals.hub).toMatchObject({ endpoints: 3, agents: 3, machines: 2, bridges: 2, messages: 1, local_messages: 1, errors: 0 });
      expect(stats.weekly.at(-1)).toMatchObject({ orgs: 1, devices: 1, messages: 1, local_messages: 1 });
      const [acme] = stats.orgs;
      expect(acme).toMatchObject({ handle: "acme", members: 1, devices: 1 });
      expect(acme!.hub).toMatchObject({
        endpoints: { total: 3, agent: 3, human: 0, system: 0 },
        machines: { total: 2, bridges: 2, online: 2, revoked: 0 },
        messages: { total: 1, local: 1 },
        deliveries: { pending: 1 },
      });
      for (const leak of ["vault", "4417", "source", "helper", "impl", "alpha", "beta", "owner"]) expect(text).not.toContain(leak);
    });
  });
});

test("the reference server takes a credentials store from before tokens had a creation time", async () => {
  const dir = mkdtempSync(join(tmpdir(), "scp-stats-upgrade-"));
  const old = new Database(join(dir, "credentials.db"));
  old.run(
    "CREATE TABLE tokens (hash TEXT PRIMARY KEY, id TEXT, account TEXT, member TEXT, device INTEGER, name TEXT, role TEXT, revoked INTEGER DEFAULT 0, expires_at INTEGER)",
  );
  old.run("INSERT INTO tokens (hash, id, account, member, device, name, role) VALUES ('h', 'tok_old', 'acme', 'owner', 1, 'cli', 'owner')");
  old.close();
  const secret = crypto.randomUUID();
  const server = Bun.spawn([process.execPath, "--no-env-file", join(import.meta.dir, "reference-server.ts"), "--listen", "127.0.0.1:0", "--dir", dir], {
    env: { ...process.env, SCP_CONFORMANCE_ADMIN: secret },
    stdout: "pipe",
    stderr: "ignore",
  });
  try {
    const reader = server.stdout.getReader();
    let text = "";
    while (!text.includes("\n")) text += new TextDecoder().decode((await reader.read()).value);
    const url = (JSON.parse(text.slice(0, text.indexOf("\n"))) as { url: string }).url;
    const minted = await fetch(`${url}/_admin`, {
      method: "POST",
      headers: { authorization: `Bearer ${secret}`, "content-type": "application/json" },
      body: JSON.stringify({ action: "mint", account: "acme", member: "second", device: true }),
    });
    expect(minted.status).toBe(200);
    const res = await fetch(`${url}/v1/admin/stats`, { headers: { authorization: `Bearer ${secret}` } });
    expect(res.status).toBe(200);
    expect(((await res.json()) as Stats).totals).toMatchObject({ orgs: 1, users: 2, devices: { live: 2 } });
  } finally {
    server.kill();
    await server.exited;
    rmSync(dir, { recursive: true, force: true });
  }
});
