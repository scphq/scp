import { Readable } from "node:stream"
import { afterAll, beforeAll, describe, expect, setDefaultTimeout, test } from "bun:test"
import { existsSync, linkSync, mkdirSync, mkdtempSync } from "node:fs"
import { dirname, join } from "node:path"
import { LIMITS } from "@scp-dev/core"
import { type Broker, privateDir, RelayClient, socketPath, startBroker } from "@scp-dev/broker"
import { runHook } from "./hooks"
import { harnessLineage } from "./identity"
import { joinMode, setJoinMode } from "./relay"
import { parseSetupArgs } from "./setup"
import { rmSync, writeFileSync } from "node:fs"
import { processKey, writeShimBinding } from "./identity"
import { nativeCli } from "./test-setup"

setDefaultTimeout(30_000)

test("join and shell commands use the codex shim binding when the sandbox hides the harness", async () => {
  const root = mkdtempSync(join(process.env.HOME!, "sandbox-join-"))
  const dir = join(root, "relay")
  const bin = join(root, "bin")
  mkdirSync(bin)
  writeFileSync(join(bin, "ps"), "#!/bin/sh\nexit 0\n", { mode: 0o700 })
  const env = cleanEnv({ SCP_DIR: dir, SCP_HARNESS: "codex", SCP_SHIM_BINDING: "d".repeat(32), PATH: `${bin}:${process.env.PATH}` })
  const broker = await startBroker({ dir, idleMs: 0, policyPath: join(root, "policy.json"), log: () => {} })
  const parent = await RelayClient.connect(broker.socket)
  const shim = await RelayClient.connect(broker.socket)
  const key = processKey(process.pid)
  const claim = { handle: "sandbox-worker", harness: "codex", process: key, session: key }
  const clear = writeShimBinding(claim, env)
  const run = async (...args: string[]) => {
    const child = Bun.spawn([process.execPath, "--no-env-file", entry, ...args], { env, stdin: "ignore", stdout: "pipe", stderr: "pipe" })
    const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited])
    return { stdout, stderr, code }
  }
  try {
    await parent.hello({ claim: { handle: "sandbox-parent", harness: "codex" } })
    await shim.hello({ claim })
    const joined = await run("join", "--under", "sandbox-parent", "--json")
    expect([joined.code, joined.stderr]).toEqual([0, ""])
    expect(JSON.parse(joined.stdout)).toMatchObject({ address: "local/sandbox-worker", parent: "local/sandbox-parent" })
    expect((await run("whoami")).stdout.split("\n")[0]).toBe("local/sandbox-worker (agent, codex)")
    env.KIMI_CODE_SESSION_ID = "k"
    writeFileSync(join(bin, "ps"), "#!/bin/sh\nexit 1\n")
    for (const verb of ["whoami", "join"]) {
      const unread = await run(verb)
      expect(unread.code).toBe(125)
      expect(unread.stderr).toContain("could not read the process table")
    }
    writeFileSync(join(bin, "ps"), "#!/bin/sh\nexit 0\n")
    delete env.KIMI_CODE_SESSION_ID
    clear()
    const missing = await run("join", "--under", "sandbox-parent")
    expect(missing.code).toBe(125)
    expect(missing.stderr).toContain('the codex sandbox hides the harness; use relay_join {under: "sandbox-parent"} (MCP) instead')
    delete env.SCP_HARNESS
    delete env.SCP_SHIM_BINDING
    env.KIMI_CODE_SESSION_ID = "k"
    env.CODEX_THREAD_ID = "t"
    const hidden = await run("join")
    expect(hidden.code).toBe(125)
    expect(hidden.stderr).toContain("the codex sandbox hides the harness")
  } finally {
    clear()
    shim.close()
    parent.close()
    await broker.stop()
    rmSync(root, { recursive: true, force: true })
  }
})

test("join --under in a codex sandbox that blocks the relay socket names relay_join and the setting, and starts no broker", async () => {
  const root = mkdtempSync(join(process.env.HOME!, "sandbox-socket-"))
  const dir = privateDir(join(root, "relay"))
  const env = cleanEnv({ SCP_DIR: dir, SCP_HARNESS: "codex", SCP_SHIM_BINDING: "e".repeat(32), CODEX_SANDBOX: "seatbelt" })
  const clear = writeShimBinding({ handle: "boxed", harness: "codex", process: processKey(process.pid) }, env)
  const path = socketPath(dir)
  privateDir(dirname(path))
  const listener = Bun.listen({ unix: `${path}.live`, socket: { data() {} } })
  linkSync(`${path}.live`, path)
  listener.stop(true)
  writeFileSync(join(dir, "broker.lock"), `${process.pid}:${Math.floor(Date.now() / 1000)}`, { mode: 0o600 })
  try {
    const child = Bun.spawn([process.execPath, "--no-env-file", entry, "join", "boxed", "--under", "lead"], {
      env,
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    })
    const [stderr, code] = await Promise.all([new Response(child.stderr).text(), child.exited])
    expect(code).toBe(125)
    expect(stderr).toContain("the sandbox blocks the relay socket")
    expect(stderr).toContain('In a codex sandbox use relay_join {name: "boxed", under: "lead"} (MCP) instead: the scp MCP server runs outside the sandbox')
    expect(stderr).toContain("sandbox_workspace_write.network_access = true")
    expect(existsSync(join(dir, "broker.log"))).toBe(false)
  } finally {
    clear()
    rmSync(root, { recursive: true, force: true })
    if (dirname(path) !== dir) rmSync(dirname(path), { recursive: true, force: true })
  }
})

test("join --under in a codex shell with no broker running names relay_join and starts none", async () => {
  const root = mkdtempSync(join(process.env.HOME!, "sandbox-none-"))
  const dir = privateDir(join(root, "relay"))
  const env = cleanEnv({ SCP_DIR: dir, SCP_HARNESS: "codex", SCP_SHIM_BINDING: "f".repeat(32) })
  const clear = writeShimBinding({ handle: "boxed", harness: "codex", process: processKey(process.pid) }, env)
  try {
    const child = Bun.spawn([process.execPath, "--no-env-file", entry, "join", "boxed", "--under", "lead"], {
      env,
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    })
    const [stderr, code] = await Promise.all([new Response(child.stderr).text(), child.exited])
    expect(code).toBe(125)
    expect(stderr).toContain("no relay broker at")
    expect(stderr).toContain('In a codex sandbox use relay_join {name: "boxed", under: "lead"} (MCP) instead')
    expect(existsSync(join(dir, "broker.log"))).toBe(false)
    expect(existsSync(join(dir, "broker.lock"))).toBe(false)
  } finally {
    clear()
    rmSync(root, { recursive: true, force: true })
  }
})

const entry = join(import.meta.dir, "cli.ts")
const MARKERS = /^(CLAUDECODE|CLAUDE_PID|CLAUDE_CODE_|OPENCODE|GROK_|MUSE_|KIMI_|CODEX_THREAD_ID|SCP_)/
/** the router's variables, kept under SCP_CLI_NATIVE=1 so the CLI these tests start hands its verbs to the native swarm */
const ROUTER = new Set(["SCP_NATIVE", "SCP_SWARM_BIN", "SCP_ROUTE_LOG"])

function cleanEnv(extra: Record<string, string>): Record<string, string> {
  const env: Record<string, string> = {}
  for (const [key, value] of Object.entries(process.env)) if (value !== undefined && (!MARKERS.test(key) || (nativeCli && ROUTER.has(key)))) env[key] = value
  return { ...env, ...extra }
}

describe("join mode", () => {
  test("setup --join takes auto or manual, saved in the config next to the relay; auto when unset", () => {
    expect(parseSetupArgs(["--join", "manual"])).toEqual({ join: "manual" })
    expect(() => parseSetupArgs(["--join", "later"])).toThrow("--join takes auto or manual")
    const env = { HOME: mkdtempSync(join(process.env.HOME!, "join-mode-")) }
    expect(joinMode(env)).toBe("auto")
    setJoinMode(env, "manual")
    expect(joinMode(env)).toBe("manual")
  })
})

describe("swarm join, leave and name, from a session's shell", () => {
  let broker: Broker
  let peer: RelayClient
  const root = mkdtempSync(join(process.env.HOME!, "join-"))
  const dir = join(root, "relay")
  const project = join(root, "lane")
  const key = harnessLineage(process.pid).at(-1)!
  const pid = Number(key.split(":")[1])
  const env = cleanEnv({ SCP_DIR: dir, XDG_CONFIG_HOME: join(root, "config"), CLAUDECODE: "1" })
  const addresses = (all = true) => broker.core.list({ all }).map((e) => e.address)

  async function swarm(...args: string[]) {
    const child = Bun.spawn([process.execPath, "--no-env-file", entry, ...args], { stdin: "ignore", stdout: "pipe", stderr: "pipe", env, cwd: project })
    const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited])
    return { stdout, stderr, code }
  }

  const hook = (event: string, extra: Record<string, unknown> = {}) =>
    runHook(["claude"], {
      env,
      cwd: project,
      stdin: Readable.from([JSON.stringify({ hook_event_name: event, cwd: project, ...extra })]),
      connect: () => RelayClient.connect(broker.socket),
      harnessPid: () => pid,
    })
  const tool = () => hook("PostToolUse", { tool_name: "Bash", tool_input: { command: "ls" } })

  beforeAll(async () => {
    mkdirSync(join(project, ".git"), { recursive: true })
    setJoinMode({ XDG_CONFIG_HOME: join(root, "config") }, "manual")
    broker = await startBroker({ dir, idleMs: 0, policyPath: join(root, "policy.json"), log: () => {} })
    peer = await RelayClient.connect(broker.socket)
    await peer.hello({ claim: { handle: "peer", harness: "codex" } })
  })
  afterAll(async () => {
    peer.close()
    await broker.stop()
  })

  test("manual mode: dark until join, listed and pushed to after it, offline with mail kept after leave, and back on join", async () => {
    expect(await hook("SessionStart", { source: "startup" })).toBeUndefined()
    expect(await tool()).toBeUndefined()
    expect(addresses().filter((a) => a.startsWith("local/claude"))).toEqual([])

    const joined = await swarm("join", "lead")
    expect([joined.code, joined.stderr, joined.stdout.split(":")[0]]).toEqual([0, "", "joined as local/lead"])
    expect((await swarm("list")).stdout).toContain("local/lead")
    await peer.request("send", { to: "lead", body: "welcome aboard" })
    expect(await tool()).toContain("welcome aboard")

    const left = await swarm("leave")
    expect([left.code, left.stdout]).toEqual([0, "local/lead left the relay: offline, no messages pushed; its mail is kept until swarm join\n"])
    expect(broker.core.list({ all: true }).find((e) => e.address === "local/lead")?.presence).toBe("offline")
    expect((await swarm("list")).stdout).not.toContain("local/lead")
    expect((await swarm("list", "--all")).stdout).toContain("local/lead")
    const queued = await swarm("send", "lead", "while you were away", "--as", "peer2")
    expect(queued.stdout).toContain("  queued: no live session holds local/lead\n")
    const live = await swarm("send", "lead", "only if live", "--live", "--as", "peer2")
    expect(live.code).not.toBe(0)
    expect(live.stderr).toContain("no live session holds local/lead: nothing was queued")
    expect(await tool()).toBeUndefined()

    expect((await swarm("join")).stdout.split(":")[0]).toBe("joined as local/lead")
    const shown = await tool()
    expect(shown).toContain("while you were away")
    expect(shown).not.toContain("only if live")
  })

  test("swarm name prints and renames the session in place; its hooks follow the new handle and never fork the old one", async () => {
    expect((await swarm("name")).stdout).toBe("local/lead\n")
    expect((await swarm("name", "boss")).stdout).toBe("local/lead is now local/boss\n")
    await peer.request("send", { to: "boss", body: "renamed mail" })
    expect(await tool()).toContain("renamed mail")
    expect((await swarm("join", "chief")).stdout.split(":")[0]).toBe("joined as local/chief")
    await hook("SessionStart", { source: "resume" })
    expect(addresses().filter((a) => ["local/lead", "local/boss", "local/chief"].includes(a) || a.startsWith("local/claude"))).toEqual(["local/chief"])
    const taken = await swarm("name", "peer")
    expect(taken.code).not.toBe(0)
    expect(taken.stderr).toContain("peer is held by a live endpoint: pick another name")
  })
})

describe("swarm join --under, adopt and unlink", () => {
  let broker: Broker
  let orch: RelayClient
  let human: RelayClient
  const root = mkdtempSync(join(process.env.HOME!, "adopt-"))
  const dir = join(root, "relay")
  const project = join(root, "lane")
  const env = cleanEnv({ SCP_DIR: dir, XDG_CONFIG_HOME: join(root, "config"), CLAUDECODE: "1" })
  const view = (address: string) => broker.core.list({ all: true }).find((e) => e.address === address)

  async function swarm(...args: string[]) {
    const child = Bun.spawn([process.execPath, "--no-env-file", entry, ...args], { stdin: "ignore", stdout: "pipe", stderr: "pipe", env, cwd: project })
    const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited])
    return { stdout, stderr, code }
  }

  beforeAll(async () => {
    mkdirSync(join(project, ".git"), { recursive: true })
    broker = await startBroker({ dir, idleMs: 0, policyPath: join(root, "policy.json"), log: () => {} })
    orch = await RelayClient.connect(broker.socket)
    await orch.hello({ claim: { handle: "orch", harness: "codex" } })
    human = await RelayClient.connect(broker.socket)
    await human.hello({ human: true, tty: true })
  })
  afterAll(async () => {
    orch.close()
    human.close()
    await broker.stop()
  })

  test("join --under links the session under its parent: list --tree nests it and its scope narrows to the parent's", async () => {
    await human.request("rules_set", { endpoint: "orch", out: ["tree:children"], in: ["*"] })
    const other = await RelayClient.connect(broker.socket)
    await other.hello({ claim: { handle: "other", harness: "codex" } })
    expect((await swarm("join", "app")).code).toBe(0)
    expect((await swarm("send", "other", "before")).code).toBe(0)
    const joined = await swarm("join", "--under", "orch")
    expect([joined.code, joined.stderr, joined.stdout.split(":")[0]]).toEqual([0, "", "joined as local/app under local/orch"])
    expect(view("local/app")).toMatchObject({ parent: "local/orch", depth: 1 })
    const tree = (await swarm("list", "--tree")).stdout.split("\n")
    expect(tree.findIndex((line) => line.startsWith("  local/app"))).toBe(tree.findIndex((line) => line.startsWith("local/orch")) + 1)
    const refused = await swarm("send", "other", "after")
    expect(refused.code).not.toBe(0)
    other.close()
  })

  test("adopt: an agent's shell links a root it may message at once; a child under another parent is asked; a cycle is refused", async () => {
    const solo = await RelayClient.connect(broker.socket)
    await solo.hello({ claim: { handle: "solo", harness: "codex" } })
    await human.request("rules_set", { endpoint: "orch", out: ["*"] })
    const byAgent = await swarm("adopt", "solo")
    expect([byAgent.code, byAgent.stdout]).toEqual([0, "local/solo now sits under local/app\n"])
    expect(view("local/solo")).toMatchObject({ parent: "local/app", depth: 2 })
    const ward = await RelayClient.connect(broker.socket)
    await ward.hello({ claim: { handle: "ward", harness: "codex" } })
    await human.request("adopt", { endpoint: "ward", parent: "orch" })
    const asked = await swarm("adopt", "ward")
    expect(asked.stdout).toMatch(/^asked local\/ward to link under local\/app; it accepts with swarm link accept [a-z0-9]+\n$/)
    const { messages } = await ward.request<{ messages: { id: string; link?: { parent: string } }[] }>("inbox")
    expect(messages[0]?.link).toEqual({ parent: "local/app" })
    const cycle = await human.request("adopt", { endpoint: "orch", parent: "solo" }).catch((error: Error) => error.message)
    expect(cycle).toContain("cannot go under its own descendant")
    solo.close()
    ward.close()
  })

  test("unlink: the session may not detach itself; the human puts it back at the root with its subtree", async () => {
    const self = await swarm("unlink")
    expect(self.code).not.toBe(0)
    expect(self.stderr).toContain("only the human at a terminal unlinks it")
    expect(await human.request("unlink", { endpoint: "app" })).toMatchObject({ parent: "local/orch", endpoint: { parent: null, depth: 0 } })
    expect(view("local/solo")).toMatchObject({ parent: "local/app", depth: 1 })
    expect((await swarm("send", "other", "free again")).code).toBe(0)
  })

  test("link accept from the session's shell accepts a short request id", async () => {
    const keeper = await RelayClient.connect(broker.socket)
    await keeper.hello({ claim: { handle: "keeper", harness: "codex" } })
    await human.request("adopt", { endpoint: "app", parent: "keeper" })
    const { requested: id } = await orch.request<{ requested: string }>("adopt", { endpoint: "app" })
    await human.request("unlink", { endpoint: "app" })
    keeper.close()
    const accepted = await swarm("link", "accept", id.slice(-6))
    expect(accepted).toEqual({ code: 0, stderr: "", stdout: "local/app now sits under local/orch\n" })
    expect(view("local/app")).toMatchObject({ parent: "local/orch", depth: 1 })
    expect((await swarm("link", "accept")).code).not.toBe(0)
  })

  test("a terminal adopts under a live parent while ignoring inherited name and grant", async () => {
    const parent = await RelayClient.connect(broker.socket)
    const child = await RelayClient.connect(broker.socket)
    try {
      await parent.hello({ claim: { handle: "terminal-parent", harness: "claude-code", session: "terminal-parent-session" } })
      await child.hello({ claim: { handle: "terminal-child", harness: "cli" } })
      let output = ""
      let drained!: () => void
      const closed = new Promise<void>((resolve) => {
        drained = resolve
      })
      const command = Bun.spawn([process.execPath, "--no-env-file", entry, "adopt", "terminal-child", "--parent", "terminal-parent"], {
        cwd: project,
        env: cleanEnv({ SCP_DIR: dir, XDG_CONFIG_HOME: join(root, "config"), SCP_NAME: "terminal-parent", SCP_GRANT: "inherited-grant" }),
        terminal: {
          data: (_terminal, data) => {
            output += new TextDecoder().decode(data)
          },
          exit: () => drained(),
        },
      })
      try {
        const [code] = await Promise.all([command.exited, closed])
        expect({ code, output: output.replace(/\r/g, "") }).toEqual({ code: 0, output: "local/terminal-child now sits under local/terminal-parent\n" })
      } finally {
        command.terminal?.close()
      }
      expect(view("local/terminal-child")).toMatchObject({ parent: "local/terminal-parent", depth: 1 })
      expect(broker.core.log({}).find((row) => row.event === "adopt" && row.detail.target === "local/terminal-child")?.detail).toMatchObject({
        by: "local/",
        auth: "tty",
      })
    } finally {
      parent.close()
      child.close()
    }
  })
})

describe("a resumed Claude Code session", () => {
  test("its hooks in a new harness process send the payload's session id and take back its named endpoint; name passes --take-over", async () => {
    const root = mkdtempSync(join(process.env.HOME!, "resume-"))
    const dir = join(root, "relay")
    const project = join(root, "lane")
    mkdirSync(join(project, ".git"), { recursive: true })
    const env = cleanEnv({ SCP_DIR: dir, XDG_CONFIG_HOME: join(root, "config"), CLAUDECODE: "1" })
    const clock = { now: Date.now() }
    const broker = await startBroker({ dir, idleMs: 0, policyPath: join(root, "policy.json"), log: () => {}, now: () => clock.now })
    const session = "0b8c6a52-5d2e-4c4f-9a3e-1f2d3c4b5a69"
    const tool = (pid: number) =>
      runHook(["claude"], {
        env,
        cwd: project,
        stdin: Readable.from([JSON.stringify({ hook_event_name: "PostToolUse", cwd: project, session_id: session, tool_name: "Bash", tool_input: {} })]),
        connect: () => RelayClient.connect(broker.socket),
        harnessPid: () => pid,
      })
    const run = async (...args: string[]) => {
      const child = Bun.spawn([process.execPath, "--no-env-file", entry, ...args], { env, cwd: project, stdin: "ignore", stdout: "pipe", stderr: "pipe" })
      const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited])
      return { stdout, stderr, code }
    }
    const peer = await RelayClient.connect(broker.socket)
    try {
      await peer.hello({ claim: { handle: "peer", harness: "codex" } })
      const refused = await run("name", "peer", "--take-over", "--as", "other")
      expect(refused.code).not.toBe(0)
      expect(refused.stderr).toContain("only the human at a terminal takes over another endpoint")
      await tool(process.pid)
      const first = broker.core.list({ all: true }).find((e) => e.address === "local/claude-lane")!
      broker.core.rename({ kind: "endpoint", id: first.id, auth: "session" }, { handle: "orch" })
      clock.now += (LIMITS.hookIdleS + 1) * 1000
      await tool(process.ppid)
      expect(broker.core.list({ all: true }).filter((e) => e.address === "local/orch" || e.address === "local/claude-lane")).toMatchObject([
        { id: first.id, address: "local/orch", presence: "online" },
      ])
    } finally {
      peer.close()
      await broker.stop()
      rmSync(root, { recursive: true, force: true })
    }
  })
})
