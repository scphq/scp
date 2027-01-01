import { afterAll, afterEach, expect, test } from "bun:test"
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { createServer } from "node:net"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { PassThrough, Readable } from "node:stream"
import { CONNECT_BUDGET_MS, type Hello, RelayClient, socketPath, writeSessionMarker } from "@scp-dev/broker"
import { GENERIC_HARNESSES } from "@scp-dev/core"
import { runRelayMcp } from "@scp-dev/mcp"
import labels from "../../core/src/testing/fixtures/agent-code.json"
import { backgroundHandle, backgroundLine, namePrompt } from "./claude"
import { readState, startOutcome } from "./claude-bg"
import { waitingLine } from "./codex"
import { HOOK_DEADLINE_MS, hookEntries, isTranscriptOf, NO_INJECT, runHook, transcriptTitle, WAKE } from "./hooks"
import { codeLookup, drawsCode, HARNESS_IDS, type IdentityInput, initialClaim, readShimBinding, relayIdentity, writeMuseLaunch } from "./identity"
import { shimBinding, shimClaims } from "./mcp"
import { CHAT_HARNESS } from "./mcpb"
import { setSetupConfig } from "./relay"
import { spawnName } from "./remote-spawn"
import { SETUP_HARNESSES } from "./setup"
import { workerName } from "./spawn"
import settingsFixture from "./testing/fixtures/claude-hooks.json"
import drawsFixture from "./testing/fixtures/draws-code.json"

const cleanups: (() => void)[] = []
afterEach(() => {
  for (const cleanup of cleanups.splice(0).reverse()) cleanup()
})

const key = "pid:123:fixture"
// A macOS temporary directory is too long to hold a Unix socket.
const temp = process.platform === "win32" ? tmpdir() : "/tmp"
const root = mkdtempSync(join(temp, "scp-work-"))
afterAll(() => rmSync(root, { recursive: true, force: true }))
const cwd = join(root, "fern")
mkdirSync(join(cwd, ".git"), { recursive: true })
const thread = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b"
const spent = `kwt_${"b".repeat(64)}`
const code = /^claude-(?=[a-f]*[0-9])(?=[0-9]*[a-f])[a-f0-9]{6}$/

function home(mode?: "folder" | "code", hooks = true) {
  const dir = mkdtempSync(join(temp, "scp-code-"))
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }))
  const env = { HOME: dir, SCP_DIR: dir, PATH: dir }
  if (hooks) {
    mkdirSync(join(dir, ".claude"))
    writeFileSync(join(dir, ".claude/settings.json"), JSON.stringify(settingsFixture.find((item) => item.name === "user")!.user))
  }
  if (mode) setSetupConfig(env, undefined, mode)
  return env
}

function identity(env: Record<string, string>, harness = "claude-code"): IdentityInput {
  return { env, harness, fallbackHarness: "hook", cwd, harnessPid: () => 123, startOf: () => "fixture", psTable: () => new Map() }
}

type Reply =
  | "found"
  | "empty"
  | "refused"
  | "closed"
  | "malformed"
  | "address"
  | "invalid"
  | "unknown"
  | "other"
  | "reconnect"
  | number
  | { harness: string | null }
type Frame = { connection: number; method: string; params: Hello & { from?: string } }

async function stub(dir: string, reply: Reply | Reply[] = "found", address?: string, parent: string | null = null) {
  const frames: Frame[] = []
  const rows = new Set(["kept"])
  let claimDelay = 0
  let observations = 0
  let connections = 0
  const path = socketPath(dir)
  const server = createServer((socket) => {
    socket.on("error", () => {})
    const connection = ++connections
    let bytes = ""
    socket.on("data", (chunk) => {
      bytes += chunk
      for (let end = bytes.indexOf("\n"); end >= 0; end = bytes.indexOf("\n")) {
        const { method, params, id } = JSON.parse(bytes.slice(0, end))
        bytes = bytes.slice(end + 1)
        frames.push({ connection, method, params })
        const observe = params.observe && params.self
        const answer = observe && Array.isArray(reply) ? reply[observations++] : reply
        const send = (body: object) => socket.write(`${JSON.stringify({ jsonrpc: "2.0", id, ...body })}\n`)
        if (params.claim?.ticket === spent) {
          send({ error: { code: -32000, message: "spent", data: { code: "unauthorized" } } })
          continue
        }
        if (params.claim) {
          rows.add(params.claim.handle)
          address ??= `local/${params.claim.handle}`
        }
        if (observe && answer === "closed") return socket.end()
        if (observe && answer === "invalid") return socket.end("not json\n")
        const endpoint = observe
          ? answer === "empty"
            ? null
            : { address: "team/desk/kept", harness: typeof answer === "object" && "harness" in answer ? answer.harness : "claude-code" }
          : { address, parent, harness: params.claim?.harness, title: null }
        const result = method === "inject" ? { offered: [] } : method === "whoami" ? { address, labels: {} } : { endpoint, capabilities: [] }
        const delay = params.claim ? claimDelay : observe && typeof answer === "number" ? answer : 0
        if (delay) {
          const timer = setTimeout(() => send({ result }), delay)
          socket.on("close", () => clearTimeout(timer))
        } else if (observe && answer === "malformed") send({ result: { capabilities: [] } })
        else if (observe && answer === "address") send({ result: { endpoint: { harness: "muse", address: ["local", "/", "kept"] }, capabilities: [] } })
        else if (observe && answer === "refused") send({ error: { code: -32602, message: "unsupported", data: { code: "invalid_params" } } })
        else if (observe && (answer === "unknown" || answer === "other"))
          send({ error: { code: -32601, message: answer === "unknown" ? "no method hello" : "no method list", data: { code: "method_not_found" } } })
        else send({ result })
        if (reply === "reconnect" && method === "status") socket.end()
      }
    })
  })
  await new Promise<void>((ready, fail) => server.once("error", fail).listen(path, ready))
  cleanups.push(() => server.close())
  const connect = () => RelayClient.connect(path)
  return {
    frames,
    connect,
    rows,
    delayClaim: (ms: number) => {
      claimDelay = ms
    },
  }
}

async function start(input: IdentityInput, reply?: Reply, meta?: object) {
  const dir = input.env.SCP_DIR!
  const { frames, connect } = await stub(dir, reply)
  const stream = new PassThrough()
  if (meta) {
    stream.write(`${JSON.stringify({ method: "initialize", id: 1, params: {} })}\n`)
    stream.write(`${JSON.stringify({ method: "tools/call", id: 2, params: { name: "relay_whoami", _meta: meta } })}\n`)
  }
  const server = runRelayMcp({ ...shimClaims(input, dir), connect, input: stream, output: () => {} })
  try {
    const end = Date.now() + 2000
    while (!frames.some((frame) => frame.method === "status") && Date.now() < end) await Bun.sleep(5)
  } finally {
    stream.end()
    await server
  }
  return frames
}

async function hook(env: Record<string, string>, payload: object, address?: string, parent?: string, harness = "claude") {
  const { frames, connect } = await stub(env.SCP_DIR!, harness === "claude" ? "found" : "empty", address, parent)
  await runHook([harness, NO_INJECT], { ...identity(env), env, stdin: Readable.from([JSON.stringify(payload)]), connect })
  return frames
}

const methods = (frames: Frame[]) => frames.map((f) => f.method)
const claim = (frames: Frame[]) => frames.find((f) => f.params.claim)?.params.claim

test("the code fixture covers known harnesses and every label", () => {
  for (const word of [
    ...HARNESS_IDS.keys(),
    ...HARNESS_IDS.values(),
    ...GENERIC_HARNESSES,
    ...SETUP_HARNESSES,
    ...Object.keys(labels.words),
    CHAT_HARNESS,
    "claude-cowork",
  ]) {
    expect(drawsFixture).toHaveProperty(word)
  }
})

for (const item of settingsFixture) {
  test(`Claude Code settings: ${item.name}`, async () => {
    const env = home("code", false)
    const project = join(env.HOME, "fern")
    const user = join(env.HOME, "custom" in item ? "custom" : ".claude")
    if ("launcher" in item) Object.assign(env, { SCP_CLI_ARGV: JSON.stringify(item.launcher) })
    if ("custom" in item) Object.assign(env, { CLAUDE_CONFIG_DIR: user })
    mkdirSync(user)
    mkdirSync(join(project, ".git"), { recursive: true })
    mkdirSync(join(project, ".claude"))
    mkdirSync(join(project, "nested"))
    for (const [file, value] of [
      [join(user, "settings.json"), item.user],
      [join(project, ".claude/settings.json"), item.project],
      [join(project, ".claude/settings.local.json"), item.local],
    ] as const) {
      if (value === "directory") mkdirSync(file)
      else if (value) writeFileSync(file, value === "broken" ? "{" : JSON.stringify(value))
    }
    const input = { ...identity(env), cwd: join(project, "nested") }
    const frames = await start(input, "empty")
    expect(methods(frames)).toEqual(["hello", "hello", "status"])
    expect(frames[0]?.params.observe).toBe(true)
    const expected = item.draw ? expect.stringMatching(code) : "claude-fern"
    expect(claim(frames)?.handle).toEqual(expected)
    expect(relayIdentity(input).handle).toEqual(expected)
  })
}

test("a direct mount recognizes its own launcher without SCP_CLI_ARGV", () => {
  const env = home("code")
  const hooks = hookEntries("claude", { launcher: [process.execPath, process.argv[1]!] })
  writeFileSync(join(env.HOME, ".claude/settings.json"), JSON.stringify({ hooks }))
  expect(relayIdentity(identity(env)).handle).toMatch(code)
})

test("a hookless client keeps an unseen hook's handle even without an id", async () => {
  const frames = await start(identity(home("code", false)), "found")
  expect(frames.map((f) => f.params.observe ?? f.params.claim?.handle ?? f.method)).toEqual([true, "kept", "status"])
})

test("only Claude Code draws and session ids are independent of naming", () => {
  const env = home("code")
  for (const [harness, draws] of Object.entries(drawsFixture)) {
    const input = identity(env, harness)
    expect(drawsCode(harness)).toBe(draws)
    const claim = initialClaim({ ...input, codes: true, harnessSession: thread })
    expect(claim.harness_session).toBe(draws || ["codex", "codex-desktop", "claude-cowork"].includes(harness) ? thread : undefined)
    const shim = shimClaims(input, env.SCP_DIR)
    expect(Boolean(shim.lookupClaim)).toBe(draws)
    if (draws) expect(shim.claim.handle).toBeUndefined()
    else expect(shim.claim).toEqual(initialClaim({ ...input, codes: false }))
  }
  const hosted = shimClaims({ ...identity(env, "codex"), t3Hosted: () => true }, env.SCP_DIR)
  expect(hosted.claim.harness).toBe("t3code")
  expect(hosted.claim.handle).toBe("t3code-fern")
  expect(hosted.lookupClaim).toBeUndefined()
  const claude = shimClaims({ ...identity(env), t3Hosted: () => true }, env.SCP_DIR)
  expect(claude.claim.harness).toBe("t3code")
  expect(claude.lookupClaim).toBeDefined()
})

for (const harness of ["codex", "kimi", "grok"]) {
  test(`${harness} uses folder requests in code mode, including after a refused ticket`, async () => {
    for (const extra of [{}, { SCP_WAKE_TICKET: spent }]) {
      const run = (mode: "folder" | "code") => start(identity({ ...home(mode), ...extra }, harness), "empty")
      const frames = await run("code")
      const requests = (frames: Frame[]) => frames.map(({ params: { instance, ...params }, ...frame }) => ({ ...frame, params, instance: !!instance }))
      expect(requests(frames)).toEqual(requests(await run("folder")))
      expect(claim(frames)?.handle).toBe(`${harness}-fern`)
    }
  })
}

for (const mode of [undefined, "folder", "code"] as const) {
  test(`${mode ?? "unset"} MCP startup request count and order`, async () => {
    const frames = await start(identity({ ...home(mode), CLAUDE_CODE_SESSION_ID: "session" }))
    expect(methods(frames)).toEqual(mode === "code" ? ["hello", "hello", "status"] : ["hello", "status"])
    if (mode === "code") {
      expect(frames.map((f) => f.connection)).toEqual([2, 1, 1])
      expect(frames[0]?.params).toMatchObject({ observe: true, self: [key], harness_session: "session" })
    }
    expect(claim(frames)).toMatchObject({ handle: mode === "code" ? "kept" : "claude-fern", derived: true })
  })

  for (const session_id of [undefined, "session"]) {
    test(`${mode ?? "unset"} hook request count with session ${session_id ?? "absent"}`, async () => {
      const frames = await hook(home(mode), { hook_event_name: "SessionStart", session_id })
      const observe = mode === "code" && !session_id
      expect(methods(frames)).toEqual(observe ? ["hello", "hello", "event", "status"] : ["hello", "event", "status"])
      expect(claim(frames)?.handle).toEqual(mode !== "code" ? "claude-fern" : observe ? "kept" : expect.stringMatching(code))
      if (observe) expect(frames[0]?.params).toMatchObject({ observe: true, self: [key] })
    })
  }
}

test("MCP joins with its own code when another harness holds the process key", async () => {
  const frames = await start(identity(home("code")), { harness: "muse" })
  expect(methods(frames)).toEqual(["hello", "hello", "status"])
  expect(frames[0]?.params.self).toEqual([key])
  expect(claim(frames)).toMatchObject({ process: key, harness: "claude-code", handle: expect.stringMatching(code), derived: true })
})

test("failed observations do not draw, but an empty observation or unknown hello does", async () => {
  const env = home("code")
  const resolve = codeLookup(env.SCP_DIR, env)
  const initial = initialClaim({ ...identity(env), codes: true, harnessSession: "mine" })
  await expect(resolve(initial)).rejects.toThrow()
  const failures = [{ harness: "bad name" }, "closed", "invalid", "malformed", "address", "refused", "other"] as const
  await stub(env.SCP_DIR, [...failures, "empty", "unknown"])
  for (const _ of failures) await expect(resolve(initial)).rejects.toThrow()
  for (let i = 0; i < 2; i++) expect(await resolve(initial)).toMatchObject({ handle: expect.stringMatching(code), derived: true })
})

function expectKept({ frames, rows }: Awaited<ReturnType<typeof stub>>) {
  expect(frames.flatMap((f) => (f.params.claim ? [f.params.claim.handle] : []))).toEqual(["kept"])
  expect([...rows]).toEqual(["kept"])
}

async function command(env: Record<string, string>, script: string) {
  const child = Bun.spawn([process.execPath, "--no-env-file", "-e", script], {
    cwd: import.meta.dir,
    env,
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  })
  const [exit, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()])
  return { exit, stdout, stderr }
}

async function mcpRetry(failure: Reply, delay: number) {
  const env = home("code")
  const broker = await stub(env.SCP_DIR, [failure, delay], "local/kept")
  const input = new PassThrough()
  const bindings: (string | undefined)[] = []
  const errors: string[] = []
  const server = runRelayMcp({
    ...shimClaims(identity(env), env.SCP_DIR),
    connect: broker.connect,
    input,
    heartbeatMs: 50,
    output: () => {},
    bound: (claim) => bindings.push(claim.handle),
    log: (line) => errors.push(line),
  })
  try {
    const end = Date.now() + (typeof failure === "number" ? CONNECT_BUDGET_MS : 0) + 3000
    while (!bindings.length && Date.now() < end) await Bun.sleep(10)
    expect(errors).toHaveLength(1)
    if (typeof failure === "number") expect(errors[0]).toContain("did not answer in time")
    expect(bindings).toEqual(["kept"])
    expect(broker.frames.filter((f) => f.params.observe)).toHaveLength(2)
    expectKept(broker)
  } finally {
    input.end()
    await server
  }
}

async function joinFixture(reply: Reply | Reply[], harness = "claude", hooks = true) {
  const env = { ...home("code", hooks), SCP_HARNESS: "codex" }
  writeFileSync(join(env.PATH, "ps"), `#!/bin/sh\necho "${process.pid} 1 Wed Jan 1 00:00:00 2025 claude"\n`, { mode: 0o700 })
  const broker = await stub(env.SCP_DIR, reply)
  const run = (...names: string[]) =>
    command(
      env,
      `import { joinCommand } from "./join"; await joinCommand({ harness: ${JSON.stringify(harness)} }, ${JSON.stringify(names)}, ${JSON.stringify(cwd)}, console.log)`,
    )
  return { broker, run }
}

for (const harness of ["claude-code", "mcp", "hook", "cli", "shell", null]) {
  test(`join keeps the handle of a ${harness} row on the same process`, async () => {
    const { broker, run } = await joinFixture({ harness })
    const result = await run()
    expect([result.exit, result.stderr]).toEqual([0, ""])
    expect(result.stdout).toContain("joined as local/kept")
    expectKept(broker)
  })
}

test("Kimi joins on its folder claim with or without a picked name", async () => {
  for (const names of [[], ["lead"]]) {
    const { broker, run } = await joinFixture("refused", "kimi")
    expect((await run(...names)).exit).toBe(0)
    expect(methods(broker.frames)).toEqual(["hello"])
    expect(broker.frames[0]?.params).toMatchObject({ claim: { derived: true, handle: "kimi-fern" }, join: names.length ? { handle: "lead" } : {} })
  }
})

for (const hooks of [false, true]) {
  test(`Claude join observes before choosing a default with hooks ${hooks ? "installed" : "missing"}`, async () => {
    const { broker, run } = await joinFixture("empty", "claude", hooks)
    expect((await run()).exit).toBe(0)
    expect(methods(broker.frames)).toEqual(["hello", "hello"])
    expect(broker.frames[0]?.params.observe).toBe(true)
    expect(claim(broker.frames)?.handle).toEqual(hooks ? expect.stringMatching(code) : "claude-fern")
  })
}

test("a picked join name goes only in join.handle", async () => {
  const { broker, run } = await joinFixture("empty")
  const result = await run("lead")
  expect([result.exit, result.stderr]).toEqual([0, ""])
  expect(methods(broker.frames)).toEqual(["hello", "hello"])
  expect(broker.frames[0]?.params.observe).toBe(true)
  expect(broker.frames[1]?.params).toMatchObject({ claim: { derived: true, handle: expect.stringMatching(code) }, join: { handle: "lead" } })
})

test("relay_join sends the picked name only in join.handle", async () => {
  const env = home("code")
  setSetupConfig(env, "manual", "code")
  const { frames, connect } = await stub(env.SCP_DIR)
  const input = new PassThrough()
  const server = runRelayMcp({ ...shimClaims(identity(env), env.SCP_DIR), connect, input, output: () => {} })
  input.end('{"id":1,"method":"initialize","params":{}}\n{"id":2,"method":"tools/call","params":{"name":"relay_join","arguments":{"name":"lead"}}}\n')
  await server
  expect(frames[0]?.params.observe).toBe(true)
  expect(frames[1]?.params).toMatchObject({ claim: { derived: true, handle: "kept" }, join: { handle: "lead" } })
})

test("join leaves another harness on its handle and draws its own code", async () => {
  const { broker, run } = await joinFixture({ harness: "muse" })
  const result = await run()
  expect([result.exit, result.stderr]).toEqual([0, ""])
  const handle = claim(broker.frames)?.handle ?? ""
  expect(handle).toMatch(code)
  expect(result.stdout).toContain(`joined as local/${handle}`)
  expect([...broker.rows]).toEqual(["kept", handle])
})

async function joinRetry(failure: Reply, delay: number) {
  const { broker, run } = await joinFixture([failure, delay])
  const first = await run()
  expect(first.exit).not.toBe(0)
  if (typeof failure === "number") expect(first.stderr).toContain("did not answer in time")
  expect(claim(broker.frames)).toBeUndefined()
  const next = await run()
  expect([next.exit, next.stderr]).toEqual([0, ""])
  expect(next.stdout).toContain("joined as local/kept")
  expect(broker.frames.filter((f) => f.params.observe)).toHaveLength(2)
  expectKept(broker)
}

test("MCP and join retry a closed observation and wait for a 300 ms reply", async () => {
  await Promise.all([mcpRetry("closed", 300), joinRetry("closed", 300)])
})

test(
  "MCP and join retry after the claim connection budget expires",
  async () => {
    const began = Date.now()
    await Promise.all([mcpRetry(CONNECT_BUDGET_MS + 1000, 0), joinRetry(CONNECT_BUDGET_MS + 1000, 0)])
    expect(Date.now() - began).toBeGreaterThanOrEqual(CONNECT_BUDGET_MS - 10)
  },
  CONNECT_BUDGET_MS + 5000,
)

test("the observer retries a live broker whose socket appears late", async () => {
  const env = home("code")
  writeFileSync(join(env.SCP_DIR, "broker.lock"), String(process.pid))
  const initial = initialClaim({ ...identity(env), codes: true })
  const [result] = await Promise.all([codeLookup(env.SCP_DIR, env)(initial), Bun.sleep(60).then(() => stub(env.SCP_DIR))])
  expect(result.handle).toBe("kept")
})

test("the hook observer connects with only the remaining time", async () => {
  const env = home("code")
  const { connect } = await stub(env.SCP_DIR)
  const budgets: (number | undefined)[] = []
  await runHook(["claude", "SessionStart", NO_INJECT], {
    ...identity(env),
    env,
    stdin: Readable.from(["{}"]),
    remaining: () => 487,
    connect: (_, retry) => {
      budgets.push(retry?.budgetMs)
      return connect()
    },
  })
  expect(budgets).toHaveLength(2)
  expect(budgets[1]).toBe(487)
})

for (const [grant, answer] of [
  [undefined, "found"],
  ["krt_grant", "found"],
  ["krt_grant", "empty"],
] as const) {
  test(`a refused wake ticket retries observation before claiming ${grant ? "with" : "without"} a grant (${answer})`, async () => {
    const env = { ...home("code"), SCP_WAKE_TICKET: spent, ...(grant ? { SCP_GRANT: grant } : {}), CLAUDE_CODE_SESSION_ID: "session" }
    const { frames, connect } = await stub(env.SCP_DIR, ["empty", "closed", answer])
    const input = new PassThrough()
    const server = runRelayMcp({ ...shimClaims(identity(env), env.SCP_DIR), connect, input, output: () => {}, heartbeatMs: 25 })
    try {
      const end = Date.now() + 1500
      while (!frames.some((f) => f.method === "status") && Date.now() < end) await Bun.sleep(5)
      const handle = answer === "found" ? "kept" : expect.stringMatching(code)
      expect(frames.slice(0, 5).map((f) => f.params.observe ?? f.params.claim?.handle)).toEqual([true, expect.stringMatching(code), true, true, handle])
      expect(frames[1]?.params.claim?.ticket).toBe(spent)
      expect(frames[2]?.params).toMatchObject({ self: [key], harness_session: "session" })
      expect(frames[4]?.params.claim?.ticket).toBeUndefined()
      expect(frames[4]?.params.claim?.grant).toBe(grant)
    } finally {
      input.end()
      await server
    }
  })
}

test("a refused wake ticket observes only for an unnamed claim", async () => {
  const direct = await start(identity({ ...home("code"), SCP_WAKE_TICKET: spent }))
  expect(direct.map((f) => f.params.observe ?? f.params.claim?.handle ?? f.method)).toEqual([true, "kept", true, "kept", "status"])
  const named = await start(identity({ ...home("code"), SCP_WAKE_TICKET: spent, SCP_NAME: "picked" }))
  expect(methods(named)).toEqual(["hello", "hello", "status"])
  expect(named[1]?.params.claim?.handle).toBe("picked")
})

test("a reconnect without a token reuses the settled claim", async () => {
  const env = home("code")
  const { frames, connect } = await stub(env.SCP_DIR, "reconnect", "local/claude-3fa9c2")
  const input = new PassThrough()
  const bindings: (string | undefined)[] = []
  const server = runRelayMcp({
    ...shimClaims(identity(env), env.SCP_DIR),
    connect,
    input,
    heartbeatMs: 25,
    output: () => {},
    bound: (claim) => bindings.push(claim.handle),
  })
  try {
    const end = Date.now() + 2000
    while (frames.filter((frame) => frame.params.claim).length < 2 && Date.now() < end) await Bun.sleep(5)
    expect(frames.filter((frame) => frame.params.observe)).toHaveLength(1)
    expect(bindings).toEqual(["claude-3fa9c2"])
    expect(frames.flatMap((frame) => (frame.params.claim ? [frame.params.claim.handle] : []))).toEqual(["kept", "kept"])
  } finally {
    input.end()
    await server
  }
})

for (const delay of [300, 1000]) {
  test(`a hook retries a failed observation and keeps the handle and nudge after ${delay} ms`, async () => {
    const env = home("code")
    const broker = await stub(env.SCP_DIR, ["refused", delay], "local/kept")
    const run = () => runHook(["claude", "SessionStart", NO_INJECT], { ...identity(env), env, stdin: Readable.from(["{}"]), connect: broker.connect })
    expect(await run()).toBeUndefined()
    expect(claim(broker.frames)).toBeUndefined()
    expect(await run()).toContain("relay_set_title")
    expectKept(broker)
  })
}

function hookProcess(env: Record<string, string>) {
  return command(
    env,
    'import { relayHookCommand } from "./hooks"; process.exitCode = await relayHookCommand(["claude", "SessionStart", "--no-inject"], () => { throw Error() })',
  )
}

test("a slow claim shares the hook deadline with the observation", async () => {
  const env = { ...home("code"), CLAUDE_PID: "123", SCP_HOOK_DEADLINE_MS: "1500" }
  const broker = await stub(env.SCP_DIR, ["refused", 700], "local/kept")
  expect(await hookProcess(env)).toEqual({ exit: 0, stdout: "", stderr: "" })
  expect(claim(broker.frames)).toBeUndefined()
  broker.delayClaim(1300)
  const began = Date.now()
  expect(await hookProcess(env)).toEqual({ exit: 0, stdout: "", stderr: "" })
  expect(Date.now() - began).toBeLessThan(1950)
  expectKept(broker)
})

test(
  "a hook uses its remaining time, exits silently at its deadline and observes again next time",
  async () => {
    const env = { ...home("code"), CLAUDE_PID: "123" }
    const broker = await stub(env.SCP_DIR, [400, HOOK_DEADLINE_MS + 1000, "found"], "local/kept")
    const reply = await runHook(["claude", "SessionStart", NO_INJECT], {
      ...identity(env),
      env,
      stdin: Readable.from(["{}"]),
      connect: broker.connect,
      remaining: () => 100,
    })
    expect(reply).toBeUndefined()
    expect(methods(broker.frames)).toEqual(["hello"])
    const run = () => hookProcess(env)
    const began = Date.now()
    expect(await run()).toEqual({ exit: 0, stdout: "", stderr: "" })
    const elapsed = Date.now() - began
    expect(elapsed).toBeGreaterThanOrEqual(HOOK_DEADLINE_MS - 50)
    expect(elapsed).toBeLessThan(HOOK_DEADLINE_MS + 500)
    expect(claim(broker.frames)).toBeUndefined()
    const next = await run()
    expect(next.exit).toBe(0)
    expect(next.stdout).toContain("relay_set_title")
    expect(broker.frames.filter((f) => f.params.self)).toHaveLength(3)
    expectKept(broker)
  },
  HOOK_DEADLINE_MS + 3000,
)

test("Kimi records its resume id and claims the folder without observation", async () => {
  const env = home("code")
  const marker = join(env.SCP_DIR, "session")
  const broker = await stub(env.SCP_DIR, "refused")
  const run = () =>
    runHook(["kimi", "SessionStart", NO_INJECT], {
      ...identity(env),
      env: { ...env, SCP_KIMI_SESSION_FILE: marker },
      stdin: Readable.from(['{"session_id":"fixture"}']),
      connect: broker.connect,
    })
  await run()
  expect(readFileSync(marker, "utf8")).toBe("fixture")
  expect(methods(broker.frames)).toEqual(["hello", "event", "status"])
  expect(claim(broker.frames)?.handle).toBe("kimi-fern")
  await run()
  expect(existsSync(marker)).toBeTrue()
})

test("manual join records launcher resume ids before skipping the claim", async () => {
  for (const [harness, file, field] of [
    ["kimi", "SCP_KIMI_SESSION_FILE", "session_id"],
    ["agy", "SCP_AGY_CONVERSATION_FILE", "conversationId"],
  ] as const) {
    const env = home("code")
    setSetupConfig(env, "manual", "code")
    const marker = join(env.SCP_DIR, "session")
    await runHook([harness, "SessionStart", NO_INJECT], {
      ...identity(env),
      env: { ...env, [file]: marker },
      stdin: Readable.from([JSON.stringify({ [field]: "fixture" })]),
      connect: async () => {
        throw Error("unexpected connection")
      },
    })
    expect(readFileSync(marker, "utf8")).toBe("fixture")
  }
})

test("a manual shim publishes its process before claiming and replaces the binding after hello", async () => {
  for (const name of [undefined, "picked"]) {
    const env = { ...home("code"), SCP_SHIM_BINDING: "ab12", ...(name ? { SCP_NAME: name } : {}) }
    setSetupConfig(env, "manual", "code")
    const shim = shimClaims({ ...identity(env), t3Hosted: () => true }, env.SCP_DIR)
    const binding = shimBinding(shim, env)
    cleanups.push(binding.clear)
    const read = () => readShimBinding(env, 77, undefined)
    expect(read()).toEqual({ process: key, harness: "t3code", handle: name ?? "t3code" })
    expect(shim.claim.handle).toBe(name)
    const { frames, connect } = await stub(env.SCP_DIR, "empty", "local/actual")
    const input = new PassThrough()
    const server = runRelayMcp({ ...shim, connect, input, output: () => {}, bound: binding.bound })
    try {
      expect(shim.membership(key)).toHaveProperty("dark")
      writeSessionMarker(env.SCP_DIR, key, { joined: true, handle: "joined" })
      input.write('{"id":1,"method":"initialize","params":{}}\n{"id":2,"method":"tools/call","params":{"name":"relay_whoami"}}\n')
      const end = Date.now() + 1500
      while (read()?.handle !== "actual" && Date.now() < end) await Bun.sleep(5)
      expect(read()?.handle).toBe("actual")
      expect(claim(frames)?.handle).toBe("joined")
      expect(claim(frames)?.derived).toBeUndefined()
    } finally {
      input.end()
      await server
    }
  }
})

test("an OpenCode wake hook claims its folder without observation", async () => {
  const env = home("code")
  const { frames, connect } = await stub(env.SCP_DIR, "empty")
  await runHook(["opencode", WAKE, "1"], { ...identity(env), env, stdin: Readable.from(["{}"]), connect })
  expect(methods(frames)).toEqual(["hello", "wake", "inject"])
  expect(claim(frames)?.handle).toBe("opencode-fern")
})

test("only a supplied handle bypasses observation, even with a grant or ticket", async () => {
  for (const env of [{ SCP_GRANT: "krt_grant" }, { SCP_WAKE_TICKET: `kwt_${"a".repeat(64)}` }, { SCP_NAME: "named" }]) {
    const frames = await start(identity({ ...home("code"), ...env }))
    expect(methods(frames)).toEqual(env.SCP_NAME ? ["hello", "status"] : ["hello", "hello", "status"])
    expect(claim(frames)?.handle).toBe(env.SCP_NAME ?? "kept")
  }
  const named = await start({ ...identity(home("code")), as: "picked" })
  expect(methods(named)).toEqual(["hello", "status"])
  expect(claim(named)?.handle).toBe("picked")
  const marker = home("code")
  writeSessionMarker(marker.SCP_DIR, key, { joined: true, handle: "joined" })
  const joined = await start(identity(marker))
  expect(methods(joined)).toEqual(["hello", "status"])
  expect(claim(joined)?.handle).toBe("joined")
  const muse = home("code")
  cleanups.push(writeMuseLaunch(key, { name: "launched" }, muse))
  const launched = await start(identity(muse, "muse"))
  expect(methods(launched)).toEqual(["hello", "status"])
  expect(claim(launched)?.handle).toBe("launched")
})

test("a deferred Codex shim claims its folder with the tool call's thread id", async () => {
  const input = identity(home("code"), "codex")
  input.psTable = () => new Map([[123, { ppid: 1, start: "fixture", args: "codex app-server" }]])
  const frames = await start(input, "empty", { threadId: thread })
  expect(frames.some((f) => f.params.observe)).toBe(false)
  expect(claim(frames)).toMatchObject({ harness_session: thread, session: `codex:${thread}`, handle: "codex-fern" })
})

for (const mode of ["code", "folder"] as const) {
  for (const from of ["prompt", "summary"]) {
    test(`${mode} ${from} inference follows the broker handle and parent`, async () => {
      const transcript = join(root, "fixture.jsonl")
      writeFileSync(transcript, '{"type":"summary","summary":"Fix tests"}')
      const payload = from === "prompt" ? { hook_event_name: "UserPromptSubmit", prompt: "Fix tests" } : { hook_event_name: "Stop", session_title: "Fix tests" }
      const infer = async (address: string, parent?: string, extra = {}, harness = "claude") => {
        const frames = await hook({ ...home(mode), ...extra }, { ...payload, session_id: "fixture", transcript_path: transcript }, address, parent, harness)
        return frames.filter((frame) => frame.method === "title_infer").map((frame) => frame.params.from)
      }
      const address = "local/claude-3fa9c2-2"
      expect(await infer("local/kimi-3fa9c2-2", undefined, {}, "kimi")).toEqual([from])
      expect(await infer(address)).toEqual(mode === "code" ? [] : [from])
      expect(await infer("local/claude-fern")).toEqual([from])
      expect(await infer(address, "local/parent")).toEqual([from])
      expect(await infer(address, undefined, { SCP_GRANT: "krt_grant" })).toEqual([from])
      expect(await infer(address, undefined, { SCP_UNDER: "local/parent" })).toEqual([from])
    })
  }
}

test("transcript paths follow the platform's session rules", () => {
  for (const [path, session, posix, windows] of [
    ["/p/s.jsonl", "s", true, false],
    ["/p/s.jsonl/", "s", false, false],
    ["/p/s.jsonl", "p/s", true, false],
    ["/p\\s.jsonl", "p\\s", true, false],
    ["//server/share/s.jsonl", "s", true, false],
    ["p/s.jsonl", "s", false, false],
    ["/p/t.jsonl", "s", false, false],
    ["/p/x-s.jsonl", "s", false, false],
    ["C:\\p\\s.jsonl", "s", false, true],
    ["d:/p/s.jsonl", "s", false, true],
    ["C:\\s.jsonl", "s", false, true],
    ["C:\\p\\s.jsonl\\", "s", false, false],
    ["C:/p/s.jsonl/", "s", false, false],
    ["C:/p/s.jsonl", "p/s", false, false],
    ["C:\\p\\s.jsonl", "p\\s", false, false],
    ["C:\\p\\t.jsonl", "s", false, false],
    ["C:\\p\\x-s.jsonl", "s", false, false],
    ["\\\\server\\share\\s.jsonl", "s", false, false],
    ["\\\\?\\C:\\p\\s.jsonl", "s", false, false],
    ["\\\\.\\C:\\p\\s.jsonl", "s", false, false],
    ["\\p\\s.jsonl", "s", false, false],
    ["C:s.jsonl", "s", false, false],
    ["1:\\p\\s.jsonl", "s", false, false],
    ["p\\s.jsonl", "s", false, false],
  ] as const) {
    const label = `${path} for session ${session}`
    expect(isTranscriptOf(path, session, "darwin"), label).toBe(posix)
    expect(isTranscriptOf(path, session, "linux"), label).toBe(posix)
    expect(isTranscriptOf(path, session, "win32"), label).toBe(windows)
  }
})

test("transcriptTitle reads a summary from a Windows drive path", () => {
  const dir = home(undefined, false).SCP_DIR
  const path = process.platform === "win32" ? join(dir, "s.jsonl") : "C:\\p\\s.jsonl"
  const previous = process.cwd()
  try {
    process.chdir(dir)
    writeFileSync(path, '{"type":"summary","summary":"Fix tests"}')
    expect(transcriptTitle(path, "s", "win32")).toBe("Fix tests")
  } finally {
    process.chdir(previous)
  }
})

test("code identity keeps Cowork and other launcher folders and supplied names", () => {
  const env = home("code")
  for (const [harness, prefix] of [
    ["claude-cowork", "cowork"],
    ["agy", "agy"],
    ["grok", "grok"],
    ["kimi", "kimi"],
    ["t3code", "t3code"],
  ] as const) {
    const input = identity(env, harness)
    const handle = harness === "claude-cowork" ? "cowork-session" : `${prefix}-fern`
    expect(relayIdentity(input)).toMatchObject({ handle, derived: true })
    expect(relayIdentity({ ...input, as: "picked" }).handle).toBe("picked")
  }
})

for (const mode of ["code", "folder"] as const) {
  test(`${mode} spawn defaults for local and remote workers`, () => {
    const env = home(mode)
    const argv = ["env", "A=1", "/bin/claude"]
    const shape = mode === "code" ? code : /^claude-[a-z0-9]{5}$/
    expect(workerName(argv, undefined, env)).toMatch(shape)
    expect(spawnName({}, argv, env)).toMatch(shape)
    const codex = mode === "code" ? /^codex-(?=[a-f]*[0-9])(?=[0-9]*[a-f])[a-f0-9]{6}$/ : /^codex-[a-z0-9]{5}$/
    expect(workerName(["codex"], undefined, env)).toMatch(codex)
    expect(spawnName({}, ["codex"], env)).toMatch(codex)
    const kimi = mode === "code" ? /^kimi-(?=[a-f]*[0-9])(?=[0-9]*[a-f])[a-f0-9]{6}$/ : /^kimi-[a-z0-9]{5}$/
    expect(workerName(["kimi"], undefined, env)).toMatch(kimi)
    expect(spawnName({}, ["kimi"], env)).toMatch(kimi)
    expect(spawnName({}, ["claude-code"], env)).toStartWith("claude-code-")
    expect(spawnName({ name: "local/picked" }, argv, env)).toBe("picked")
    expect(workerName(["a".repeat(90)], undefined, env)).toHaveLength(63)
  })

  test(`${mode} Claude network prompt and background watch`, () => {
    const env = home(mode)
    const claimed = backgroundHandle(env, cwd)
    expect(namePrompt(undefined, [], env, cwd)).toEqual([
      "--append-system-prompt",
      mode === "code"
        ? "You are on the SCP network."
        : "You are on the SCP network as claude-fern. Pick a short descriptive name for yourself with `swarm name <name>` when you know what you're working on.",
    ])
    expect(namePrompt("picked", [], env, cwd)).toEqual([])
    expect(namePrompt(undefined, [], { ...env, SCP_NAME: "picked" }, cwd)[1]).toContain("on the SCP network as picked.")
    const shown = { address: "local/actual", connections: 1, parent: "local/lead" }
    expect(backgroundLine("id", claimed, true, shown)).toBe(
      "swarm claude: background session id is local/actual on SCP under local/lead; messages wake it through its inbox. swarm claude attach id opens it",
    )
    const hooks = backgroundLine("id", claimed, true, { ...shown, connections: 0 })
    expect(hooks).toContain("local/actual")
    if (mode === "code") {
      expect(hooks).not.toContain("local/claude-fern")
      expect(backgroundLine("id", claimed, true)).not.toContain("local/")
      expect(backgroundLine("id", backgroundHandle(env, cwd, "picked"), false)).toContain("local/picked")
    } else {
      expect(hooks).toBe(
        "swarm claude: background session id is not on SCP yet: it claims local/claude-fern once its scp server connects, and its hooks show it as local/actual. swarm claude attach id opens it",
      )
      expect(backgroundLine("id", claimed, false)).toBe(
        "swarm claude: background session id is local/claude-fern on SCP; messages wake it through its inbox. swarm claude attach id opens it",
      )
    }
  })

  test(`${mode} failed background start state remains readable`, async () => {
    const env = { ...home(mode), SCP_CLAUDE_BG_CONFIRM_S: "0.01" }
    writeFileSync(join(env.PATH, process.platform === "win32" ? "claude.exe" : "claude"), "", { mode: 0o700 })
    const id = "1a2b3c4d"
    const entry = { id, sessionId: thread, cwd }
    const result = await startOutcome(id, backgroundHandle(env, cwd), env, {
      exec: async () => ({ code: 0, out: JSON.stringify([entry]) }),
      now: () => 1,
    })
    expect(result).toHaveProperty("died")
    const state = readState(env, id)
    expect(state).toMatchObject({ sessionId: thread, cwd, failed: { at: 1 } })
    if (mode === "code") expect(state).not.toHaveProperty("handle")
    else expect(state?.handle).toBe("claude-fern")
    await startOutcome(id, backgroundHandle(env, cwd, "picked"), env, {
      exec: async () => ({ code: 0, out: JSON.stringify([entry]) }),
      now: () => 1,
    })
    expect(readState(env, id)?.handle).toBe("picked")
  })

  test(`${mode} headless Codex and Muse waiting lines`, () => {
    const codes = mode === "code"
    expect(waitingLine("codex", "id", "cx", codes, "local/actual")).toBe("swarm codex: cx waiting for messages (thread id)")
    expect(waitingLine("codex", "id", undefined, codes)).toBe("swarm codex: waiting for messages (thread id)")
    expect(waitingLine("muse", "id", "mu", codes, "local/actual")).toBe("swarm muse: mu waiting for messages (session id)")
    expect(waitingLine("muse", "id", "mu", codes)).toBe("swarm muse: mu waiting for messages (session id)")
  })
}
