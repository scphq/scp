import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import type { Subprocess } from "bun";
import type { XAllow, XLimits } from "@scp-dev/core";
import type { HubRole, HubWakeOptions } from "@scp-dev/hub";
import { DockerTarget } from "./docker-target";
import { containerImage, hostedConformance, postgresServer, relayBinary, selectedTargets } from "./environment";
import type { ReviewFixture } from "./objectives/review-fixtures";
export { DockerTarget } from "./docker-target";

export type ContactOp = "invite" | "accept" | "decline" | "revoke" | "block" | "update";
export type ContactOptions = { allow?: XAllow[]; dir?: "in" | "out" | "both"; limits?: XLimits | null };
export type MintOptions = { device?: boolean; name?: string; expiresIn?: number };

export interface Target {
  start(limits?: Record<string, number>, wake?: Partial<HubWakeOptions>, extraServeArgs?: string[], env?: Record<string, string>): Promise<{ url: string }>;
  mint(account: string, member: string, opts?: MintOptions): Promise<{ token: string; credentialId: string }>;
  revoke(credentialId: string): Promise<void>;
  contact(op: ContactOp, account: string, peer: string, opts?: ContactOptions): Promise<{ account: string; peer: string; state: string | null }>;
  device(op: "approve" | "deny", userCode: string, account?: string, member?: string): Promise<void>;
  restart(): Promise<void>;
  stop(): Promise<void>;
  readonly url: string;
}
export const targetNames = [
  "ts",
  "rust-sqlite",
  ...(postgresServer ? ["rust-pg"] : []),
  ...(containerImage ? ["docker"] : []),
  ...(hostedConformance ? ["hosted"] : []),
].filter((name) => !selectedTargets || selectedTargets.includes(name));
/** what the hosted relay does not serve, so its target skips the scenarios that need it */
export const hostedOmits = {
  contacts: "the hosted relay keeps no cross-account contacts",
  dashboardApi: "the hosted relay serves its signed-in console, not the bearer dashboard API",
} as const;
export const enabled = (name: string) => (name === "docker" ? !!containerImage : name === "hosted" ? hostedConformance : name === "ts" || !!relayBinary);

export async function waitFor<T>(check: () => T | Promise<T>, what: string, timeoutMs = 10000): Promise<Exclude<T, undefined | null | false>> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const value = await check();
    if (value) return value as Exclude<T, undefined | null | false>;
    await Bun.sleep(20);
  }
  throw new Error(`timed out waiting for ${what}`);
}
export async function terminate(child: Subprocess) {
  if (child.exitCode !== null) return;
  child.kill("SIGTERM");
  const timer = setTimeout(() => child.kill("SIGKILL"), 2000);
  try {
    await child.exited;
  } finally {
    clearTimeout(timer);
  }
}
export async function command(args: string[], env: Record<string, string | undefined> = process.env, timeoutMs = 10000, cwd?: string) {
  const child = Bun.spawn(args, { env, ...(cwd === undefined ? {} : { cwd }), stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const timer = setTimeout(() => child.kill("SIGKILL"), timeoutMs);
  try {
    const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
    if (code !== 0) throw new Error(`command failed (${code}): ${stderr}`);
    return stdout;
  } finally {
    clearTimeout(timer);
    await terminate(child);
  }
}
/** whether `pid` still runs */
function running(pid: number) {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

/** a relay process this test process does not parent, so the runner, which kills its children on a test's timeout, leaves it to the target */
type Relay = { pid: number; gone: () => boolean };

async function terminateRelay(relay: Relay) {
  if (relay.gone()) return;
  const signal = (name: NodeJS.Signals) => {
    try {
      process.kill(relay.pid, name);
    } catch {}
  };
  signal("SIGTERM");
  const kill = Date.now() + 2000;
  let killed = false;
  while (!relay.gone()) {
    if (!killed && Date.now() >= kill) {
      signal("SIGKILL");
      killed = true;
    }
    await Bun.sleep(20);
  }
}

export class ProcessTarget implements Target {
  url = "";
  private relay?: Relay;
  private root = mkdtempSync(join(tmpdir(), "scp-conformance-target-"));
  private secret = crypto.randomUUID();
  private store = `sqlite://${join(this.root, "relay.db")}`;
  private database?: string;
  private admin?: InstanceType<typeof Bun.SQL>;
  private limits: Record<string, number> = {};
  private wake: Partial<HubWakeOptions> = {};
  private docker?: DockerTarget;
  private extraServeArgs: string[] = [];
  private adminUrl?: string;
  private env: Record<string, string> = {};
  private owners = new Map<string, string>();
  private get adminRoute() {
    return this.name === "ts" || this.name === "hosted";
  }
  constructor(readonly name: string) {
    if (name === "docker") this.docker = new DockerTarget();
  }
  async start(limits: Record<string, number> = {}, wake: Partial<HubWakeOptions> = {}, extraServeArgs: string[] = [], env: Record<string, string> = {}) {
    this.env = env;
    if (this.name === "hosted" && Object.keys(wake).length) throw new Error("the hosted relay takes no wake options");
    const rustWake = Object.fromEntries(Object.entries(wake).filter(([, value]) => typeof value !== "number" || Number.isFinite(value)));
    if (this.docker) {
      const result = await this.docker.start(limits, rustWake, extraServeArgs);
      this.url = result.url;
      return result;
    }
    this.limits = limits;
    this.extraServeArgs = extraServeArgs;
    this.wake = this.adminRoute ? wake : rustWake;
    if (this.name === "rust-pg" && !this.database) {
      this.database = `scp_conformance_${crypto.randomUUID().replaceAll("-", "")}`;
      this.admin = new Bun.SQL(postgresServer!);
      await this.admin.unsafe(`CREATE DATABASE ${this.database}`);
      const url = new URL(postgresServer!);
      url.pathname = `/${this.database}`;
      this.store = url.toString();
    }
    await this.launch();
    return { url: this.url };
  }
  private async launch() {
    const listen = this.url ? new URL(this.url).host : "127.0.0.1:0";
    const args =
      this.name === "ts" || this.name === "hosted"
        ? [
            process.execPath,
            "--no-env-file",
            join(import.meta.dir, `${this.name === "ts" ? "reference" : "hosted"}-server.ts`),
            "--listen",
            listen,
            "--dir",
            this.root,
          ]
        : [resolve(relayBinary!), "serve", "--listen", listen, "--store", this.store];
    args.push(...this.extraServeArgs);
    for (const [key, value] of Object.entries(this.limits)) args.push("--limit", `${key}=${value}`);
    for (const [key, value] of Object.entries(this.wake).filter(([, value]) => typeof value !== "number" || Number.isFinite(value)))
      args.push("--wake", `${key}=${value}`);
    const pidFile = join(this.root, "relay.pid");
    rmSync(pidFile, { force: true });
    const child = Bun.spawn(["/bin/sh", "-c", '"$@" & echo $! > "$0"', pidFile, ...args], {
      env: { ...process.env, ...this.env, SCP_CONFORMANCE_ADMIN: this.secret },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });
    const started = await child.exited;
    if (started !== 0) throw new Error(`the relay did not start (${started})`);
    const pid = Number(readFileSync(pidFile, "utf8"));
    let closed = false;
    const relay: Relay = { pid, gone: () => closed || !running(pid) };
    this.relay = relay;
    let listening = "";
    let stderr = "";
    void new Response(child.stderr).text().then((text) => {
      stderr = text;
    });
    void (async () => {
      let pending = "";
      for await (const chunk of child.stdout) {
        pending += new TextDecoder().decode(chunk);
        for (;;) {
          const end = pending.indexOf("\n");
          if (end < 0) break;
          const line = pending.slice(0, end);
          pending = pending.slice(end + 1);
          try {
            const event = JSON.parse(line);
            if (event.event === "listening" && typeof event.url === "string") {
              listening = event.url;
              if (typeof event.admin === "string") this.adminUrl = event.admin;
            }
          } catch {
            /* Non-contract output cannot signal readiness. */
          }
        }
      }
      closed = true;
    })();
    this.url = await waitFor(
      () => {
        if (relay.gone()) throw new Error(`relay exited: ${stderr}`);
        return listening;
      },
      `${this.name} listening`,
      this.name === "rust-pg" ? 60000 : 10000,
    );
    await waitFor(async () => (await fetch(`${this.url}/health`)).ok, "relay health");
  }
  /** `GET /v1/admin/stats` on the serving origin, with the operator secret unless `authorization` overrides it; only ts and hosted serve it */
  stats(query = "", init: RequestInit = {}) {
    const headers = new Headers(init.headers);
    if (!headers.has("authorization")) headers.set("authorization", `Bearer ${this.secret}`);
    return fetch(`${this.url}/v1/admin/stats${query}`, { ...init, headers });
  }
  private async tsAdmin(body: object) {
    const response = await fetch(`${this.adminUrl ?? this.url}/_admin`, {
      method: "POST",
      headers: { authorization: `Bearer ${this.secret}`, "content-type": "application/json" },
      body: JSON.stringify(body),
    });
    if (!response.ok) throw new Error(`admin failed: ${response.status} ${await response.text()}`);
    return response.json();
  }
  async mint(account: string, member: string, opts: MintOptions = {}) {
    if (this.docker) return this.docker.mint(account, member, opts);
    if (this.adminRoute) return (await this.tsAdmin({ action: "mint", account, member, ...opts })) as { token: string; credentialId: string };
    await command([resolve(relayBinary!), "account", "create", account, "--store", this.store]);
    const output = JSON.parse(
      await command([
        resolve(relayBinary!),
        "token",
        "create",
        "--store",
        this.store,
        "--account",
        account,
        "--member",
        member,
        ...(opts.device ? ["--device"] : []),
        ...(opts.name ? ["--name", opts.name] : []),
        ...(opts.expiresIn !== undefined ? ["--expires-in", String(opts.expiresIn)] : []),
      ]),
    );
    return { token: output.token as string, credentialId: output.credential_id as string };
  }
  async membership(account: string, member: string, role: HubRole | null) {
    await this.tsAdmin({ action: "membership", account, member, role });
  }
  async seedReview(account: string, fixture: ReviewFixture | { kind: "unknown-claim"; endpoint: string } | { kind: "legacy-hold"; id: string }) {
    if (fixture.kind === "unknown-claim" || fixture.kind === "legacy-hold") {
      if (this.env.SCP_TEST_HOOKS !== "1" || !/^[a-z0-9][a-z0-9-]{0,31}$/.test(account)) throw new Error("Invalid claim fixture");
      // The hosted fixture persists one SQLite file per account under an opaque name.
      const stores = this.adminRoute
        ? Array.from(
            new Bun.Glob(this.name === "hosted" ? "do/**/*.sqlite" : `${account}.db`).scanSync({ cwd: this.root, absolute: true }),
            (f) => `sqlite://${f}`,
          )
        : [this.store];
      for (const store of stores) {
        const db = new Bun.SQL(store);
        try {
          if (this.name !== "rust-pg") await db`PRAGMA busy_timeout = 5000`;
          if (this.name === "hosted") {
            if (!(await db`SELECT 1 FROM sqlite_schema WHERE name = 'machines'`).length) continue;
            if (!(await db`SELECT 1 FROM machines WHERE user_id = ${`org_${account}`}`).length) continue;
          }
          if (fixture.kind === "legacy-hold") {
            const [hold] = await db<{ origin: string }[]>`SELECT origin FROM judge_holds WHERE id = ${fixture.id} AND state = 'held'`;
            if (!hold) continue;
            const { machine, tty, obj, objHolder, obj_holder } = JSON.parse(hold.origin);
            if (!(this.adminRoute ? objHolder : obj_holder)) throw new Error("Missing holder snapshot");
            const origin = this.adminRoute ? { machine, obj } : { machine, tty };
            await db`UPDATE judge_holds SET origin = ${JSON.stringify(origin)} WHERE id = ${fixture.id} AND state = 'held'`;
            return;
          }
          const rows = this.adminRoute
            ? await db`UPDATE endpoints SET obj_controller = NULL WHERE id = ${fixture.endpoint} AND auth = 'account' AND obj_controller IS NOT NULL RETURNING id`
            : await db`UPDATE endpoints SET claim_member = NULL WHERE account_id = (SELECT id FROM accounts WHERE handle = ${account})
                AND id = ${fixture.endpoint} AND claim_member IS NOT NULL RETURNING id`;
          if (rows.length === 1) return;
        } finally {
          await db.close();
        }
      }
      throw new Error(fixture.kind === "legacy-hold" ? "Missing hold" : "Missing direct claim");
    }
    if (
      (fixture.kind === "adoption" || fixture.kind === "unbound") &&
      this.env.SCP_TEST_HOOKS === "1" &&
      (this.name === "rust-sqlite" || this.name === "rust-pg")
    ) {
      // Only the disposable target store. The native relay reads the machine name from both the key and its JSON payload.
      const db = new Bun.SQL(this.store);
      try {
        if (this.name === "rust-sqlite") await db`PRAGMA busy_timeout = 5000`;
        await db.begin(async (sql) => {
          const [original] = await sql<{ account_id: string }[]>`
            DELETE FROM machines WHERE account_id = (SELECT id FROM accounts WHERE handle = ${account})
            AND name = ${fixture.machine} AND kind = 'client' RETURNING account_id`;
          if (!original) throw new Error("Missing direct machine");
          if (fixture.kind === "unbound") return;
          const [replacement] = await sql<{ payload: string }[]>`
            SELECT payload FROM machines WHERE account_id = ${original.account_id} AND name = ${fixture.replacement} AND kind = 'client'`;
          if (!replacement) throw new Error("Missing replacement machine");
          const payload = JSON.stringify({ ...JSON.parse(replacement.payload), name: fixture.machine });
          await sql`UPDATE machines SET name = ${fixture.machine}, payload = ${payload}
            WHERE account_id = ${original.account_id} AND name = ${fixture.replacement}`;
        });
      } finally {
        await db.close();
      }
      return;
    }
    await this.tsAdmin({ action: "seed-review", account, fixture });
  }
  async seedUnconfirmedHold(id: string) {
    if (this.name !== "rust-sqlite" && this.name !== "rust-pg") throw new Error("requires a native relay store");
    const db = new Bun.SQL(this.store);
    try {
      const rows = await db`UPDATE judge_holds SET state='releasing' WHERE id=${id} AND state='held' RETURNING id`;
      if (rows.length !== 1) throw new Error("expected one held message");
    } finally {
      await db.close();
    }
  }
  async unauthenticatedSeedStatus(): Promise<number> {
    if (this.name !== "hosted" || !this.adminUrl) throw new Error("hosted admin unavailable");
    const response = await fetch(`${this.adminUrl}/_admin`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ action: "seed-review", account: `rev-${crypto.randomUUID().slice(0, 10)}`, fixture: { kind: "unbound", machine: "x" } }),
    });
    await response.body?.cancel();
    return response.status;
  }
  async revoke(credentialId: string) {
    if (this.docker) return this.docker.revoke(credentialId);
    if (this.adminRoute) {
      await this.tsAdmin({ action: "revoke", credentialId });
      return;
    }
    await command([resolve(relayBinary!), "token", "revoke", "--store", this.store, credentialId]);
  }
  async contact(op: ContactOp, account: string, peer: string, opts: ContactOptions = {}) {
    if (this.docker) return this.docker.contact(op, account, peer, opts);
    if (this.adminRoute)
      return (await this.tsAdmin({ action: "contact", op, account, peer, ...opts })) as { account: string; peer: string; state: string | null };
    const args = [resolve(relayBinary!), "contact", op, peer, "--store", this.store, "--account", account];
    if (opts.allow !== undefined) args.push("--allow", JSON.stringify(opts.allow));
    if (opts.dir !== undefined) args.push("--dir", opts.dir);
    if (opts.limits !== undefined) args.push("--limits", JSON.stringify(opts.limits));
    return JSON.parse(await command(args)) as { account: string; peer: string; state: string | null };
  }
  async device(op: "approve" | "deny", userCode: string, account?: string, member?: string) {
    if (this.docker) return this.docker.device(op, userCode, account, member);
    if (this.adminRoute) {
      await this.tsAdmin({ action: op, userCode, account, member });
      return;
    }
    await command([
      resolve(relayBinary!),
      "device",
      op,
      userCode,
      "--store",
      this.store,
      ...(op === "approve" ? ["--account", account!, "--member", member!] : []),
    ]);
  }
  /** the account owner's credential for the dashboard API */
  private async owner(account: string) {
    let token = this.owners.get(account);
    if (!token) {
      token = (await this.mint(account, "owner", { device: true })).token;
      this.owners.set(account, token);
    }
    return token;
  }
  private async dashboard(account: string, path: string, body?: object) {
    const response = await fetch(`${this.url}/v1/dashboard/${path}`, {
      method: body ? "POST" : "GET",
      headers: { authorization: `Bearer ${await this.owner(account)}`, ...(body ? { "content-type": "application/json" } : {}) },
      ...(body ? { body: JSON.stringify(body) } : {}),
    });
    return { status: response.status, body: (await response.json()) as Record<string, unknown> };
  }
  /** an owner turns the account's relay judge on or off: the dashboard API, or the hosted console */
  async judge(account: string, enabled: boolean): Promise<{ status: number; body: Record<string, unknown> }> {
    if (this.name !== "hosted") return this.dashboard(account, "judge", { enabled });
    await this.owner(account);
    const response = await fetch(`${this.adminUrl}/_admin`, {
      method: "POST",
      headers: { authorization: `Bearer ${this.secret}`, "content-type": "application/json" },
      body: JSON.stringify({ action: "judge", account, enabled }),
    });
    return { status: response.status, body: (await response.json()) as Record<string, unknown> };
  }
  /** the account's held messages as an owner reviews them */
  async holds(account: string, state?: string): Promise<Record<string, unknown>[]> {
    const listed =
      this.name === "hosted"
        ? await this.hostedJudge({ action: "holds", account, ...(state ? { state } : {}) })
        : await this.dashboard(account, `holds${state ? `?state=${state}` : ""}`);
    if (listed.status !== 200) throw new Error(`holds failed: ${listed.status} ${JSON.stringify(listed.body)}`);
    return listed.body.holds as Record<string, unknown>[];
  }
  /** an owner releases or refuses a held message */
  async review(account: string, review: "release" | "refuse", id: string, reason?: string) {
    if (this.name === "hosted") return this.hostedJudge({ action: "hold", account, review, id, by: "owner", ...(reason === undefined ? {} : { reason }) });
    return this.dashboard(account, `holds/${review}`, { id, ...(reason === undefined ? {} : { reason }) });
  }
  private async hostedJudge(body: object) {
    const response = await fetch(`${this.adminUrl}/_admin`, {
      method: "POST",
      headers: { authorization: `Bearer ${this.secret}`, "content-type": "application/json" },
      body: JSON.stringify(body),
    });
    return { status: response.status, body: (await response.json()) as Record<string, unknown> };
  }
  /** the store-level admin command of the native relay, run beside the serving process */
  async relayCommand(args: string[], timeoutMs = 30000) {
    return command([resolve(relayBinary!), ...args, "--store", this.store], process.env, timeoutMs);
  }
  async restart() {
    if (this.docker) return this.docker.restart();
    if (this.relay) await terminateRelay(this.relay);
    await this.launch();
  }
  /** stops the relay process gracefully and keeps its data, for {@link resume} */
  async halt() {
    if (this.relay) await terminateRelay(this.relay);
  }
  async resume() {
    await this.launch();
  }
  async stop() {
    try {
      if (this.docker) await this.docker.stop();
      if (this.relay) await terminateRelay(this.relay);
    } finally {
      try {
        if (this.admin && this.database) await this.admin.unsafe(`DROP DATABASE IF EXISTS ${this.database} WITH (FORCE)`);
      } finally {
        await this.admin?.close();
        rmSync(this.root, { recursive: true, force: true });
      }
    }
  }
}
