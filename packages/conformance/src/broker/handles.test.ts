import { expect } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { createConnection, createServer, type Socket } from "node:net";
import { join } from "node:path";
import { createInterface } from "node:readline";
import settings from "../../../cli/src/testing/fixtures/claude-hooks.json";
import { CONNECT_BUDGET_MS } from "@scp-dev/broker";
import { command as runCommand, terminate, waitFor } from "../targets";
import { harnessKey } from "./hook";
import { type BrokerFixture, brokerSuite, type Start, test } from "./suite";
import { cli, nativeBrokerTarget, socketPath } from "./target";
import type { View } from "./wire";

const session = "11111111-2222-4333-8444-555555555555";
const code = /^local\/claude-(?=[a-f]*[0-9])(?=[0-9]*[a-f])[a-f0-9]{6}$/;
const mail = "waiting before resume";
const config = "config/scp/config.json";
type Mode = "code" | "folder" | "unset";

async function setup(start: Start, mode: Mode, folder: string) {
  const broker = await start({ files: mode === "unset" ? {} : { [config]: JSON.stringify({ handles: mode }) } });
  const { target } = broker;
  const human = await broker.human();
  const cwd = join(target.home, folder);
  mkdirSync(join(cwd, ".git"), { recursive: true });
  const settingsFile = join(target.home, ".claude/settings.json");
  mkdirSync(join(target.home, ".claude"), { recursive: true });
  writeFileSync(settingsFile, JSON.stringify(settings.find((item) => item.name === "user")!.user));
  const native = target.name === "ts-native";
  const command = native ? [target.env.SCP_SWARM_BIN!] : target.name === "ts-node" ? target.command().slice(0, 2) : [process.execPath, "--no-env-file", cli];
  const env = Object.fromEntries(Object.entries(target.env).filter(([k]) => !/^(CLAUDE|CODEX_|OPENCODE|ANTIGRAVITY_|KIMI_|MUSE_|GROK_)/.test(k)));
  const cleanup: (() => void | Promise<void>)[] = [];
  const agents = async () => (await human.request<{ endpoints: View[] }>("list", { all: true, historic: true })).endpoints.filter((e) => e.kind === "agent");
  async function one() {
    const rows = await agents();
    expect(rows).toHaveLength(1);
    return rows[0]!;
  }
  async function hook(event = "SessionStart", options: { pid?: number; idless?: boolean; dir?: string; harness?: string } = {}) {
    const began = performance.now();
    const child = Bun.spawn([...command, "hook", options.harness ?? "claude", "--no-inject"], {
      cwd,
      env: { ...env, SCP_DIR: options.dir ?? target.dir, CLAUDE_PID: String(options.pid ?? process.pid) },
      stdin: new Blob([JSON.stringify({ hook_event_name: event, ...(!options.idless && { session_id: session }) })]),
      stdout: "pipe",
      stderr: "pipe",
    });
    const [exit, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    const elapsed = performance.now() - began;
    expect(exit, stderr).toBe(0);
    return { stdout, elapsed };
  }
  async function begin(options?: Parameters<typeof hook>[1]) {
    const result = await hook("SessionStart", options);
    expect(result.stdout).toContain("relay_set_title");
  }
  async function ended() {
    const old = Bun.spawn(["cat"], { stdin: "pipe", stdout: "ignore" });
    try {
      await begin({ pid: old.pid });
      const row = await one();
      await human.request("send", { to: row.address, body: mail });
      await hook("SessionEnd", { pid: old.pid });
      await waitFor(async () => (await one()).presence === "offline", "old session offline");
      return row;
    } finally {
      await terminate(old);
    }
  }
  // The old harness owns both children and exits before this test process resumes the session.
  function mcp(dir = target.dir, idless = false, harness = "claude", old?: "hook" | "MCP" | "alone") {
    const args = [...command, "mcp", "--harness", harness];
    const parent = String.raw`
      import { spawn, spawnSync } from "node:child_process";
      import { createInterface } from "node:readline";
      import { once } from "node:events";
      const {command:[bin,...args], harness, session, old} = JSON.parse(process.env.FIXTURE);
      function hook(event) {
        const result = spawnSync(bin, [...args, "hook", harness, "--no-inject"], {
          input: JSON.stringify({hook_event_name:event,session_id:session}), encoding:"utf8"
        });
        if (result.status || (event === "SessionStart" && !result.stdout.includes("relay_set_title"))) throw Error(result.stderr || "no nudge");
      }
      if (old === "hook") hook("SessionStart");
      const mcp = spawn(bin, [...args,"mcp","--harness",harness], {stdio:["pipe","inherit","inherit"]});
      const exited = once(mcp, "exit");
      for await (const line of createInterface({input:process.stdin})) {
        const {id,method} = JSON.parse(line);
        if (method === "SessionStart" || method === "SessionEnd") {
          hook(method);
          console.log(JSON.stringify({id,result:{}}));
        } else mcp.stdin.write(line+"\n");
      }
      mcp.stdin.end();
      if ((await exited)[0] !== 0) throw Error("old MCP failed");
    `;
    const child = Bun.spawn(old ? [process.execPath, "--no-env-file", "-e", parent] : args, {
      cwd,
      env: {
        ...env,
        SCP_DIR: dir,
        ...(!idless && { CLAUDE_CODE_SESSION_ID: session }),
        ...(old && { FIXTURE: JSON.stringify({ command, harness, session, old }) }),
      },
      stdin: "pipe",
      stdout: "pipe",
      stderr: "pipe",
    });
    cleanup.push(() => terminate(child));
    let out = "",
      err = "";
    async function read(stream: ReadableStream<Uint8Array>, append: (part: string) => void) {
      const decoder = new TextDecoder();
      for await (const chunk of stream) append(decoder.decode(chunk, { stream: true }));
    }
    void read(child.stdout, (part) => (out += part));
    void read(child.stderr, (part) => (err += part));
    let id = 0;
    async function request(method: string, params: object) {
      const current = ++id;
      child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id: current, method, params })}\n`);
      await child.stdin.flush();
      return waitFor(
        () => {
          for (const line of out.split("\n").slice(0, -1)) {
            const message = JSON.parse(line);
            if (message.id !== current) continue;
            if (message.error || message.result.isError) throw new Error(line);
            return message.result;
          }
          if (child.exitCode !== null) throw new Error(`MCP exited: ${err}`);
        },
        method,
        CONNECT_BUDGET_MS + 3000,
      );
    }
    const ready = request("initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "test", version: "1" } });
    async function call(name: string, args = {}): Promise<string> {
      await ready;
      const result = await request("tools/call", { name, arguments: args });
      return result.content[0].text;
    }
    return {
      ready,
      oldHook: (event: "SessionStart" | "SessionEnd") => request(event, {}),
      async finish() {
        child.stdin.end();
        expect(await child.exited, err).toBe(0);
      },
      stderr: () => err,
      call,
      async address() {
        const text = await call("relay_whoami");
        const match = /^address: (local\/\S+)$/m.exec(text);
        if (!match) throw new Error(text);
        return match[1]!;
      },
    };
  }
  async function previous(harness: "claude" | "codex", first: "hook" | "MCP" | "alone", idless = harness === "codex") {
    const relay = await proxy({});
    const old = mcp(relay.dir, idless, harness, first);
    const address = await old.address();
    const row = await one();
    expect(row.address).toBe(address);
    expect(relay.claims[0]?.process).toMatch(/^pid:/);
    expect(relay.claims[0]?.process).not.toBe(harnessKey());
    expect(relay.observations).toHaveLength(harness === "claude" && mode === "code" ? 1 : 0);
    if (first === "MCP") await old.oldHook("SessionStart");
    const { agents } = await human.request<{ agents: { id: string; harness_session: string | null }[] }>("agents");
    expect(agents.find((agent) => agent.id === row.id)?.harness_session).toBe(first === "alone" ? null : session);
    expect(await one()).toMatchObject({ id: row.id, address });
    await human.request("send", { to: address, body: mail });
    if (first !== "alone") await old.oldHook("SessionEnd");
    await old.finish();
    await waitFor(async () => (await one()).presence === "offline", "old MCP offline");
    expect(await one()).toMatchObject({ id: row.id, address });
    return row;
  }
  async function manualCodex() {
    writeFileSync(join(target.home, config), JSON.stringify({ handles: mode, join: "manual" }));
    Object.assign(env, { SCP_HARNESS: "codex", SCP_SHIM_BINDING: "ab12" });
    const shim = mcp(target.dir, true, "codex");
    await shim.ready;
    const binding = () => JSON.parse(readFileSync(join(target.dir, "bindings/key-ab12.json"), "utf8"));
    expect(binding()).toMatchObject({ process: harnessKey(), harness: "codex" });
    const bin = join(target.home, "bin");
    mkdirSync(bin);
    writeFileSync(join(bin, "ps"), "#!/bin/sh\nexit 0\n", { mode: 0o700 });
    async function joinShell(...args: string[]) {
      const child = Bun.spawn([...command, "join", ...args, "--json"], {
        cwd,
        env: { ...env, PATH: `${bin}:${env.PATH}` },
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      });
      const [exit, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
      return { exit, stdout, stderr };
    }
    return { shim, binding, joinShell };
  }
  async function proxy(options: ProxyOptions) {
    const relay = await intercept(broker, options);
    cleanup.push(relay.close);
    return relay;
  }
  return {
    broker,
    human,
    cwd,
    native,
    env,
    command,
    agents,
    one,
    hook,
    begin,
    ended,
    mcp,
    manualCodex,
    previous,
    withoutHooks: () => rmSync(settingsFile),
    proxy,
    async close() {
      for (const stop of cleanup.reverse()) await stop();
    },
  };
}

type Session = Awaited<ReturnType<typeof setup>>;
type ProxyOptions = { fallback?: boolean; holdClaim?: boolean; delay?: number; delayHello?: boolean };
type Claim = { handle: string; harness_session?: string; process: string; session: string };

// The hook RPC renders inside the broker. Removing its capability exposes the CLI's socket fallback.
async function intercept(broker: BrokerFixture, options: ProxyOptions) {
  const dir = mkdtempSync("/tmp/scp-handles-");
  const sockets = new Set<Socket>();
  const claims: Claim[] = [];
  const observations: (View | null)[] = [];
  const held = Promise.withResolvers<void>();
  let delays = 0;
  let delay = options.delay;
  function forward(socket: Socket, line: string) {
    if (!socket.destroyed) socket.write(`${line}\n`);
  }
  function late(socket: Socket, line: string) {
    if (!delay) return forward(socket, line);
    delays++;
    const ms = delay;
    delay = undefined;
    if (Number.isFinite(ms)) setTimeout(() => forward(socket, line), ms).unref();
  }
  const server = createServer((client) => {
    const upstream = createConnection(broker.target.socket);
    for (const socket of [upstream, client]) {
      sockets.add(socket);
      socket.on("error", () => socket.destroy());
      socket.on("close", () => {
        sockets.delete(socket);
        (socket === client ? upstream : client).destroy();
      });
    }
    let lookup: number | string | undefined;
    createInterface({ input: client }).on("line", (line) => {
      const { id, method, params } = JSON.parse(line);
      if (method === "hello" && params.observe && params.self) lookup = id;
      if (method === "hello" && params.claim) {
        claims.push(params.claim);
        if (options.holdClaim) {
          void held.promise.then(() => forward(upstream, line));
          return;
        }
      }
      forward(upstream, line);
    });
    createInterface({ input: upstream }).on("line", (line) => {
      const reply = JSON.parse(line);
      if (lookup !== undefined && reply.id === lookup) {
        observations.push(reply.result.endpoint);
        return late(client, line);
      }
      if (options.delayHello && reply.result?.capabilities) return late(client, line);
      if (options.fallback && reply.result?.capabilities) {
        reply.result.capabilities = reply.result.capabilities.filter((c: string) => c !== "hook");
        return forward(client, JSON.stringify(reply));
      }
      forward(client, line);
    });
  });
  await new Promise<void>((ready, fail) => server.once("error", fail).listen(socketPath(dir), ready));
  return {
    dir,
    claims,
    observations,
    release: held.resolve,
    delays: () => delays,
    close() {
      server.close();
      for (const socket of sockets) socket.destroy();
      rmSync(dir, { recursive: true, force: true });
    },
  };
}

brokerSuite("broker handle selection", (start) => {
  function check(name: string, run: (s: Session) => Promise<void>, mode: Mode = "code", folder = "fern") {
    test(name, async () => {
      const s = await setup(start, mode, folder);
      try {
        await run(s);
      } finally {
        await s.close();
      }
    });
  }

  for (const mode of ["folder", "code"] as const) {
    for (const harness of ["kimi", "grok"]) {
      check(
        `${mode}: ${harness} resumes in a new process with its folder name and unread mail`,
        async (s) => {
          const old = "pid:999999:old";
          const handle = `${harness}-fern`;
          const first = await s.broker.hook({ harness, handle, derived: true, cwd: s.cwd, process: old, session: old });
          const { id, address } = first.hello.endpoint!;
          await first.request("event", { kind: "session_start", session_id: session });
          await s.human.request("send", { to: address, body: mail });
          await first.request("event", { kind: "session_end" });
          await first.close();
          await waitFor(async () => (await s.one()).presence === "offline", "old session offline");
          const relay = await s.proxy({});
          const shim = s.mcp(relay.dir, true, harness);
          expect(await shim.address()).toBe(`local/${handle}`);
          expect(relay.observations).toEqual([]);
          expect(relay.claims).toHaveLength(1);
          expect(relay.claims[0]).toMatchObject({ harness, handle, derived: true, process: harnessKey() });
          expect(relay.claims[0]?.harness_session).toBeUndefined();
          expect(await s.one()).toMatchObject({ id, address });
          expect(await shim.call("relay_inbox")).toContain(mail);
        },
        mode,
      );
    }

    check(
      `${mode}: joining by name cannot take an offline endpoint or its mail`,
      async (s) => {
        const old = "pid:999999:old";
        const lead = await s.broker.hook({ handle: "lead", harness: "codex", process: old, session: old });
        const id = lead.hello.endpoint!.id;
        await s.human.request("send", { to: "lead", body: mail });
        await lead.request("event", { kind: "session_end" });
        await lead.close();
        await waitFor(async () => (await s.one()).presence === "offline", "lead offline");
        const { shim, joinShell } = await s.manualCodex();
        const refused = await joinShell("lead");
        const reason = nativeBrokerTarget(s.broker.target.name) ? "handle is held by another endpoint" : "lead is held by an offline endpoint";
        expect(refused.exit).not.toBe(0);
        expect(refused.stderr).toContain(reason);
        await expect(shim.call("relay_join", { name: "lead" })).rejects.toThrow(reason);
        expect(await s.one()).toMatchObject({ id, address: "local/lead", presence: "offline" });
        const owner = await s.broker.agent("lead", "codex", {}, { process: old, session: old });
        expect(owner.id).toBe(id);
        expect(await owner.request("inbox")).toMatchObject({ messages: [{ body: { text: mail } }] });
      },
      mode,
    );
  }

  check("manual Codex publishes the folder binding before swarm join", async (s) => {
    const { shim, binding, joinShell } = await s.manualCodex();
    expect(binding().handle).toBe("codex-fern");
    expect(await s.agents()).toEqual([]);
    const joined = await joinShell("worker");
    expect([joined.exit, joined.stderr]).toEqual([0, ""]);
    expect(JSON.parse(joined.stdout).address).toBe("local/worker");
    expect(await shim.address()).toBe("local/worker");
    expect(binding().handle).toBe("codex-fern");
    expect(await s.one()).toMatchObject({ address: "local/worker" });
  });

  check("swarm join without a name keeps the Codex folder", async (s) => {
    const { shim, joinShell } = await s.manualCodex();
    const joined = await joinShell();
    expect([joined.exit, joined.stderr]).toEqual([0, ""]);
    const { address, id } = JSON.parse(joined.stdout);
    expect(address).toBe("local/codex-fern");
    expect(await shim.address()).toBe(address);
    expect(await s.one()).toMatchObject({ id, address });
  });

  for (const first of ["hook", "MCP", "alone"] as const) {
    check(`Codex: ${first} first resumes with its folder and mail`, async (s) => {
      const { id, address } = await s.previous("codex", first);
      expect(address).toBe("local/codex-fern");
      if (first === "hook") await s.begin({ harness: "codex" });
      const relay = await s.proxy({});
      const shim = s.mcp(relay.dir, true, "codex");
      expect(await shim.address()).toBe(address);
      if (first === "MCP") await s.begin({ harness: "codex" });
      expect(relay.observations).toEqual([]);
      expect(relay.claims[0]).toMatchObject({ process: harnessKey(), handle: "codex-fern", derived: true });
      expect(await s.one()).toMatchObject({ id, address });
      expect(await shim.call("relay_inbox")).toContain(mail);
    });
  }

  for (const mode of ["unset", "folder", "code"] as const) {
    for (const idless of [true, false]) {
      check(
        `${mode}: hookless Claude resumes ${idless ? "without" : "with"} an id and unread mail`,
        async (s) => {
          s.withoutHooks();
          const { id, address } = await s.previous("claude", "alone", idless);
          expect(address).toBe("local/claude-fern");
          const relay = await s.proxy({});
          const shim = s.mcp(relay.dir, idless);
          expect(await shim.address()).toBe(idless ? address : "local/claude-fern-2");
          expect(relay.observations).toEqual(mode === "code" ? [null] : []);
          expect(relay.claims[0]).toMatchObject({ handle: "claude-fern", derived: true, process: harnessKey() });
          if (idless) {
            expect(await s.one()).toMatchObject({ id, address });
            expect(await shim.call("relay_inbox")).toContain(mail);
          } else {
            expect(await shim.call("relay_inbox")).not.toContain(mail);
            const owner = await s.broker.agent("claude-fern");
            expect(owner.id).toBe(id);
            expect(await owner.request("inbox")).toMatchObject({ messages: [{ body: { text: mail } }] });
          }
        },
        mode,
      );
    }
  }

  for (const first of ["hook", "MCP"] as const) {
    for (const resume of ["hook", "MCP"]) {
      check(`unseen hooks: ${first} first then ${resume} first on resume`, async (s) => {
        s.withoutHooks();
        const { id, address } = await s.previous("claude", first);
        expect(address).toMatch(first === "hook" ? code : /^local\/claude-fern$/);
        if (resume === "hook") await s.begin();
        const relay = await s.proxy({});
        const shim = s.mcp(relay.dir);
        expect(await shim.address()).toBe(address);
        expect(relay.observations.map((row) => row?.id ?? null)).toEqual([resume === "hook" ? id : null]);
        if (resume === "MCP") await s.begin();
        expect(await s.one()).toMatchObject({ id, address });
        expect(await shim.call("relay_inbox")).toContain(mail);
      });
    }
  }

  check("an idless client keeps an unseen hook's code", async (s) => {
    s.withoutHooks();
    await s.begin();
    const { id, address } = await s.one();
    expect(address).toMatch(code);
    const relay = await s.proxy({});
    expect(await s.mcp(relay.dir, true).address()).toBe(address);
    expect(relay.observations.map((row) => row?.id)).toEqual([id]);
    expect(relay.claims.map((c) => c.handle)).toEqual([address.slice(6)]);
    expect(await s.one()).toMatchObject({ id, address });
  });

  for (const mode of ["code", "folder"] as const) {
    check(
      `${mode}: a spawned Codex worker keeps its name through hook and MCP`,
      async (s) => {
        const name = mode === "code" ? "codex-3fa9c2" : "codex-x7k2p";
        const lead = await s.broker.agent("lead");
        const { token } = await lead.request<{ token: string }>("grant", { name, scope: "parent" });
        Object.assign(s.env, { SCP_NAME: name, SCP_GRANT: token });
        await s.begin({ harness: "codex" });
        const worker = async () => {
          const rows = (await s.agents()).filter((row) => row.id !== lead.id);
          expect(rows).toHaveLength(1);
          return rows[0]!;
        };
        const { id, address } = await worker();
        expect(address).toBe(`local/${name}`);
        const relay = await s.proxy({});
        expect(await s.mcp(relay.dir, true, "codex").address()).toBe(address);
        expect(relay.observations).toEqual([]);
        expect(await worker()).toMatchObject({ id, address, parent: lead.address });
      },
      mode,
    );
  }

  for (const mode of ["code", "folder", "unset"] as const) {
    for (const first of ["hook", "MCP"]) {
      check(
        `${mode}: ${first} first shares one handle`,
        async (s) => {
          if (first === "hook") await s.begin();
          const before = first === "hook" ? await s.one() : undefined;
          const shim = s.mcp();
          const address = await shim.address();
          expect(address).toMatch(mode === "code" ? code : /^local\/claude-fern$/);
          const row = before ?? (await s.one());
          expect(address).toBe(row.address);
          if (first === "MCP") await s.begin();
          const self = await s.broker.observer({ self: [harnessKey()], harness_session: session });
          expect(self.hello.endpoint).toMatchObject({ id: row.id, address });
          expect(await s.one()).toMatchObject({ id: row.id, address });
          expect(await shim.address()).toBe(address);
        },
        mode,
      );
    }
  }

  for (const first of ["hook", "MCP"]) {
    check(`resume: ${first} first keeps the code and mail`, async (s) => {
      const { id, address } = await s.ended();
      expect(address).toMatch(code);
      if (first === "hook") {
        await s.begin();
        expect(await s.one()).toMatchObject({ id, address });
      }
      const relay = await s.proxy({});
      const shim = s.mcp(relay.dir);
      expect(await shim.address()).toBe(address);
      expect(relay.observations.map((row) => row?.id ?? null)).toEqual([first === "hook" ? id : null]);
      if (first === "MCP") await s.begin();
      expect(await s.one()).toMatchObject({ id, address });
      expect(await shim.call("relay_inbox")).toContain(mail);
    });
  }

  check(
    "resume: switching to code keeps a folder handle",
    async (s) => {
      const { id, address } = await s.ended();
      expect(address).toBe("local/claude-fern-62");
      writeFileSync(join(s.broker.target.home, config), JSON.stringify({ handles: "code" }));
      await s.begin();
      const shim = s.mcp();
      expect(await shim.address()).toBe(address);
      expect(await s.one()).toMatchObject({ id, address });
      expect(await shim.call("relay_inbox")).toContain(mail);
    },
    "folder",
    "fern-62",
  );

  test("resume: switching back to folder keeps mail in either claim order", async () => {
    for (const first of ["hook", "MCP"]) {
      const s = await setup(start, "code", "fern");
      try {
        const { id, address } = await s.ended();
        expect(address).toMatch(code);
        writeFileSync(join(s.broker.target.home, config), JSON.stringify({ handles: "folder" }));
        if (first === "hook") await s.begin();
        const relay = await s.proxy({});
        const shim = s.mcp(relay.dir);
        const expected = first === "hook" ? "local/claude-fern" : address;
        expect(await shim.address()).toBe(expected);
        expect(relay.observations).toEqual([]);
        expect(relay.claims[0]).toMatchObject({ process: harnessKey(), handle: "claude-fern", derived: true });
        if (first === "MCP") await s.begin();
        expect(await s.one()).toMatchObject({ id, address: expected });
        expect(await shim.call("relay_inbox")).toContain(mail);
      } finally {
        await s.close();
      }
    }
  });

  check("hooks alone keep one code through SessionEnd", async (s) => {
    await s.begin();
    const { id, address } = await s.one();
    expect(address).toMatch(code);
    for (const event of ["UserPromptSubmit", "Stop", "SessionEnd"]) {
      await s.hook(event);
      expect(await s.one()).toMatchObject({ id, address });
    }
    expect((await s.one()).presence).toBe("offline");
  });

  check("two live MCP connections share the process session", async (s) => {
    const first = s.mcp(undefined, true);
    const address = await first.address();
    expect(address).toMatch(code);
    expect(await s.mcp(undefined, true).address()).toBe(address);
    expect(await first.address()).toBe(address);
    const row = await s.one();
    const { agents } = await s.human.request<{ agents: { id: string; connections: number }[] }>("agents");
    expect(agents.find((a) => a.id === row.id)?.connections).toBe(2);
  });

  for (const harness of ["muse", "mcp"]) {
    check(harness === "muse" ? "another harness on the process gets a separate code" : "a generic row keeps its handle on takeover", async (s) => {
      const key = harnessKey();
      const old = await s.broker.agent("kept", harness, {}, { process: key, session: key });
      const wire = await s.broker.observer({ self: [key] });
      expect(wire.hello.endpoint?.id).toBe(old.id);
      await wire.close();
      const address = await s.mcp(undefined, true).address();
      if (harness === "muse") {
        expect(address).toMatch(code);
        const rows = await s.agents();
        expect(rows).toHaveLength(2);
        expect(rows.find((r) => r.id === old.id)).toMatchObject({ harness, address: "local/kept" });
        expect(rows.find((r) => r.id !== old.id)).toMatchObject({ harness: "claude-code", address });
      } else {
        expect(address).toBe("local/kept");
        expect(await s.one()).toMatchObject({ id: old.id, harness: "claude-code", address });
      }
    });
  }

  check("Codex app-server threads request the folder and retain their suffixes", async (s) => {
    const relay = await s.proxy({});
    const threads = [session, "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b", session];
    const bin = join(s.cwd, "codex");
    symlinkSync(process.execPath, bin);
    // One app-server parent, one stdio server per thread. Only the tool call names the thread to MCP.
    writeFileSync(
      join(s.cwd, "app-server"),
      String.raw`
      import { createInterface } from "node:readline";
      import { spawn, spawnSync } from "node:child_process";
      import { once } from "node:events";
      const [bin, ...args] = JSON.parse(process.env.CLIENT);
      for (const threadId of JSON.parse(process.env.THREADS)) {
        const hook = spawnSync(bin, [...args, "hook", "codex", "--no-inject"], {
          input: JSON.stringify({ hook_event_name: "SessionStart", session_id: threadId }), encoding: "utf8",
        });
        if (hook.status || !hook.stdout.includes("relay_set_title")) throw Error(hook.stderr || "missing Codex nudge");
        const mcp = spawn(bin, [...args, "mcp", "--harness", "codex"], { stdio: ["pipe", "pipe", "inherit"] });
        const exited = once(mcp, "exit");
        const send = (id, method, params) => mcp.stdin.write(JSON.stringify({ jsonrpc:"2.0", id, method, params }) + "\n");
        send(1, "initialize", { protocolVersion:"2025-06-18", capabilities:{}, clientInfo:{name:"test",version:"1"} });
        for await (const line of createInterface({input:mcp.stdout})) {
          const reply = JSON.parse(line);
          if (reply.error || reply.result?.isError) throw Error(line);
          if (reply.id === 1) send(2, "tools/call", {name:"relay_whoami", arguments:{}, _meta:{threadId}});
          if (reply.id === 2) {
            console.log(reply.result.content[0].text.split("\n")[0]);
            mcp.stdin.end();
          }
        }
        if ((await exited)[0] !== 0) throw Error("MCP failed");
      }
    `,
    );
    const out = await runCommand(
      [bin, "app-server"],
      { ...s.env, SCP_DIR: relay.dir, CLIENT: JSON.stringify(s.command), THREADS: JSON.stringify(threads) },
      20000,
      s.cwd,
    );
    expect(relay.claims.map((c) => c.session)).toEqual(threads.map((id) => `codex:${id}`));
    expect(new Set(relay.claims.map((c) => c.process)).size).toBe(1);
    expect(relay.observations).toEqual([]);
    expect(relay.claims.map((c) => c.handle)).toEqual(threads.map(() => "codex-fern"));
    const names = ["local/codex-fern", "local/codex-fern-2", "local/codex-fern"];
    expect(out.trim().split("\n")).toEqual(names.map((name) => `address: ${name}`));
    expect((await s.agents()).map((a) => a.address).sort()).toEqual(names.slice(0, 2).sort());
  });

  check("known limit: a hook between resume lookup and claim renames once and preserves mail", async (s) => {
    const { id, address } = await s.ended();
    expect(address).toMatch(code);
    const relay = await s.proxy({ holdClaim: true });
    const shim = s.mcp(relay.dir);
    await shim.ready;
    const claim = await waitFor(() => relay.claims[0], "MCP claim after empty lookup");
    expect(relay.observations).toEqual([null]);
    expect(claim).toMatchObject({ process: harnessKey(), harness_session: session });
    const drawn = `local/${claim.handle}`;
    expect(drawn).toMatch(code);
    expect(drawn).not.toBe(address);
    await s.begin();
    expect(await s.one()).toMatchObject({ id, address, presence: "online" });
    relay.release();
    expect(await shim.address()).toBe(drawn);
    expect(await s.one()).toMatchObject({ id, address: drawn });
    expect(await shim.call("relay_inbox")).toContain(mail);
    await s.hook("UserPromptSubmit");
    expect(await shim.address()).toBe(drawn);
    expect(await s.one()).toMatchObject({ id, address: drawn });
    expect(relay.claims).toHaveLength(1);
  });

  for (const delay of [300, 1000, 4500]) {
    check(`idless hook: ${delay} ms broker delay shares the start deadline`, async (s) => {
      const key = harnessKey();
      // Ending the session clears its session key. Only the process lookup can recover the handle.
      const seed = await s.broker.hook({ handle: "claude-3fa9c2", session: key, process: key, derived: true });
      const { id, address } = seed.hello.endpoint!;
      await seed.request("status", { state: "waiting" });
      await seed.request("event", { kind: "session_end" });
      await seed.close();
      await waitFor(async () => (await s.one()).presence === "offline", "seed offline");
      const observed = await s.broker.observer({ self: [key] });
      expect(observed.hello.endpoint?.id).toBe(id);
      await observed.close();
      const relay = await s.proxy({ delay, fallback: !s.native, delayHello: s.native });
      const options = { dir: relay.dir, idless: true };
      const { stdout, elapsed } = await s.hook("SessionStart", options);
      expect(relay.delays()).toBe(1);
      expect(elapsed).toBeLessThan(3500 + 500);
      if (delay > 3500) {
        expect(elapsed).toBeGreaterThanOrEqual(3450);
        expect(stdout).toBe("");
        expect(relay.claims).toHaveLength(0);
        expect(await s.one()).toMatchObject({ id, address, presence: "offline" });
        await s.begin(options);
      } else {
        expect(elapsed).toBeGreaterThanOrEqual(delay - 10);
        expect(stdout).toContain("relay_set_title");
      }
      if (!s.native) {
        expect(relay.observations.map((row) => row?.id)).toEqual(delay > 3500 ? [id, id] : [id]);
        expect(relay.claims.map((c) => `local/${c.handle}`)).toEqual([address]);
      }
      expect(await s.one()).toMatchObject({ id, address, status: { state: "working" } });
    });
  }

  for (const delay of [1000, Infinity]) {
    check(delay === Infinity ? "MCP lookup timeout fails startup without a claim and retries" : "MCP keeps the handle after a 1000 ms lookup", async (s) => {
      await s.begin();
      const { id, address } = await s.one();
      expect(address).toMatch(code);
      const relay = await s.proxy({ delay });
      const began = performance.now();
      const shim = s.mcp(relay.dir);
      await shim.ready;
      if (delay === Infinity) {
        await waitFor(() => shim.stderr().includes("could not reach the relay broker yet"), "failed initial claim", CONNECT_BUDGET_MS + 3000);
        expect(shim.stderr()).toContain("the relay broker did not answer in time");
        expect(performance.now() - began).toBeGreaterThanOrEqual(CONNECT_BUDGET_MS - 50);
        expect(relay.claims).toHaveLength(0);
        expect(await s.one()).toMatchObject({ id, address });
      }
      expect(await shim.address()).toBe(address);
      expect(performance.now() - began).toBeGreaterThanOrEqual(990);
      expect(relay.observations.map((row) => row?.id)).toEqual(delay === Infinity ? [id, id] : [id]);
      expect(relay.claims.map((c) => `local/${c.handle}`)).toEqual([address]);
      expect(await s.one()).toMatchObject({ id, address });
    });
  }
});
