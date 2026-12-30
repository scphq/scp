import { afterEach, expect, test } from "bun:test"
import { mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { createServer } from "node:net"
import { join } from "node:path"
import { PassThrough, Readable } from "node:stream"
import { type Hello, RelayClient, socketPath, writeSessionMarker } from "@scp-dev/broker"
import { runRelayMcp } from "@scp-dev/mcp"
import { backgroundHandle, backgroundLine, namePrompt } from "./claude"
import { readState, startOutcome } from "./claude-bg"
import { waitingLine } from "./codex"
import { NO_INJECT, runHook, WAKE } from "./hooks"
import { type IdentityInput, relayIdentity, writeMuseLaunch } from "./identity"
import { shimClaims } from "./mcp"
import { setSetupConfig } from "./relay"
import { spawnName } from "./remote-spawn"
import { workerName } from "./spawn"

const cleanups: (() => void)[] = []
afterEach(() => {
  for (const cleanup of cleanups.splice(0).reverse()) cleanup()
})

const key = "pid:123:fixture"
const cwd = "/work/fern"
const thread = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b"
const code = /^claude-(?=[a-f]*[0-9])(?=[0-9]*[a-f])[a-f0-9]{6}$/

function home(mode?: "folder" | "code") {
  const dir = mkdtempSync("/tmp/scp-code-")
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }))
  const env = { HOME: dir, SCP_DIR: dir, PATH: dir }
  if (mode) setSetupConfig(env, undefined, mode)
  return env
}

function identity(env: Record<string, string>, harness = "claude-code"): IdentityInput {
  return { env, harness, fallbackHarness: "hook", cwd, harnessPid: () => 123, startOf: () => "fixture", psTable: () => new Map() }
}

type Reply = "found" | "empty" | "refused" | "wrong" | "timeout" | "reconnect"
type Frame = { connection: number; method: string; params: Hello & { from?: string } }

async function stub(dir: string, reply: Reply = "found", address = "local/claude-3fa9c2", parent: string | null = null) {
  const frames: Frame[] = []
  let connections = 0
  const path = socketPath(dir)
  const server = createServer((socket) => {
    const connection = ++connections
    let bytes = ""
    socket.on("data", (chunk) => {
      bytes += chunk
      for (let end = bytes.indexOf("\n"); end >= 0; end = bytes.indexOf("\n")) {
        const { method, params, id } = JSON.parse(bytes.slice(0, end))
        bytes = bytes.slice(end + 1)
        frames.push({ connection, method, params })
        if (params.observe && reply === "timeout") continue
        const endpoint = params.observe
          ? reply === "empty"
            ? null
            : { address: "team/desk/kept", harness: reply === "wrong" ? "muse" : "claude-code" }
          : { address, parent, harness: params.claim?.harness }
        const result = method === "inject" ? { offered: [] } : method === "whoami" ? { address, labels: {} } : { endpoint, capabilities: [] }
        const response = params.observe && reply === "refused" ? { error: { code: -32602, message: "unsupported" } } : { result }
        socket.write(`${JSON.stringify({ jsonrpc: "2.0", id, ...response })}\n`)
        if (reply === "reconnect" && method === "status") socket.end()
      }
    })
  })
  await new Promise<void>((ready, fail) => server.once("error", fail).listen(path, ready))
  cleanups.push(() => server.close())
  const connect = () => RelayClient.connect(path)
  return { frames, connect }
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
  const { frames, connect } = await stub(env.SCP_DIR!, "found", address, parent)
  await runHook([harness, NO_INJECT], { ...identity(env), env, stdin: Readable.from([JSON.stringify(payload)]), connect })
  return frames
}

const methods = (frames: Frame[]) => frames.map((f) => f.method)
const claim = (frames: Frame[]) => frames.find((f) => f.params.claim)?.params.claim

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

for (const reply of ["empty", "wrong", "refused", "timeout"] as const) {
  test(`an observation that is ${reply} still makes a derived claim`, async () => {
    const frames = await start(identity(home("code")), reply)
    expect(methods(frames)).toEqual(["hello", "hello", "status"])
    expect(claim(frames)).toMatchObject({ handle: expect.stringMatching(code), derived: true })
  })
}

test("a reconnect without a token reuses the settled claim", async () => {
  const env = home("code")
  const { frames, connect } = await stub(env.SCP_DIR, "reconnect")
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

test("a hook keeps time to claim when its deadline is close", async () => {
  const env = home("code")
  const { frames, connect } = await stub(env.SCP_DIR, "timeout")
  await runHook(["claude", "SessionStart", NO_INJECT], { ...identity(env), env, stdin: Readable.from(["{}"]), connect, remaining: () => 100 })
  expect(methods(frames)).toEqual(["hello", "event", "status"])
  expect(claim(frames)?.handle).toMatch(code)
})

test("a wake hook observes before claiming without a session id", async () => {
  const env = home("code")
  const { frames, connect } = await stub(env.SCP_DIR, "empty")
  await runHook(["opencode", WAKE, "1"], { ...identity(env), env, stdin: Readable.from(["{}"]), connect })
  expect(methods(frames)).toEqual(["hello", "hello", "wake", "inject"])
  expect(claim(frames)?.handle).toMatch(/^opencode-[0-9a-f]{6}$/)
})

test("a grant, ticket, --as, SCP_NAME, marker or launch name bypasses observation", async () => {
  for (const env of [{ SCP_GRANT: "krt_grant" }, { SCP_WAKE_TICKET: `kwt_${"a".repeat(64)}` }, { SCP_NAME: "named" }]) {
    const frames = await start(identity({ ...home("code"), ...env }))
    expect(methods(frames)).toEqual(["hello", "status"])
    if (env.SCP_NAME) expect(claim(frames)?.handle).toBe("named")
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

test("a deferred Codex shim observes with the tool call's thread id", async () => {
  const input = identity(home("code"), "codex")
  input.psTable = () => new Map([[123, { ppid: 1, start: "fixture", args: "codex app-server" }]])
  const frames = await start(input, "empty", { threadId: thread })
  expect(frames[0]?.params).toMatchObject({ observe: true, self: [key], harness_session: thread })
  expect(claim(frames)).toMatchObject({ harness_session: thread, session: `codex:${thread}`, handle: expect.stringMatching(/^codex-[0-9a-f]{6}$/) })
})

for (const mode of ["code", "folder"] as const) {
  for (const from of ["prompt", "summary"]) {
    test(`${mode} ${from} inference follows the broker handle and parent`, async () => {
      const payload = from === "prompt" ? { hook_event_name: "UserPromptSubmit", prompt: "Fix tests" } : { hook_event_name: "Stop", session_title: "Fix tests" }
      const infer = async (address: string, parent?: string, extra = {}) => {
        const frames = await hook({ ...home(mode), ...extra }, payload, address, parent, "kimi")
        return frames.filter((frame) => frame.method === "title_infer").map((frame) => frame.params.from)
      }
      const address = "local/kimi-3fa9c2-2"
      expect(await infer(address)).toEqual(mode === "code" ? [] : [from])
      expect(await infer("local/kimi-fern")).toEqual([from])
      expect(await infer(address, "local/parent")).toEqual([from])
      expect(await infer(address, undefined, { SCP_GRANT: "krt_grant" })).toEqual([from])
      expect(await infer(address, undefined, { SCP_UNDER: "local/parent" })).toEqual([from])
    })
  }
}

test("code identity draws new Cowork and launcher handles without changing supplied names", () => {
  const env = home("code")
  for (const [harness, prefix] of [
    ["claude-cowork", "cowork"],
    ["agy", "agy"],
    ["grok", "grok"],
    ["kimi", "kimi"],
    ["t3code", "t3code"],
  ] as const) {
    const input = identity(env, harness)
    expect(relayIdentity(input)).toMatchObject({ handle: expect.stringMatching(new RegExp(`^${prefix}-[0-9a-f]{6}$`)), derived: true })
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
    const shown = { address: "local/actual", connections: 1, parent: "local/lead" }
    expect(backgroundLine("id", claimed, true, shown)).toBe(
      "swarm claude: background session id is local/actual on SCP under local/lead; messages wake it through its inbox. swarm claude attach id opens it",
    )
    const hooks = backgroundLine("id", claimed, true, { ...shown, connections: 0 })
    expect(hooks).toContain("local/actual")
    if (mode === "code") {
      expect(hooks).not.toContain("local/claude-fern")
      expect(backgroundLine("id", claimed, true)).not.toContain("local/")
      expect(backgroundLine("id", backgroundHandle(env, cwd, "picked"), false)).not.toContain("local/")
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
    writeFileSync(join(env.PATH, "claude"), "", { mode: 0o700 })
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
  })

  test(`${mode} headless Codex and Muse waiting lines`, () => {
    const codes = mode === "code"
    expect(waitingLine("codex", "id", "cx", codes)).toBe(`swarm codex: ${codes ? "" : "cx "}waiting for messages (thread id)`)
    expect(waitingLine("muse", "id", "mu", codes, "local/actual")).toBe(`swarm muse: ${codes ? "local/actual" : "mu"} waiting for messages (session id)`)
    expect(waitingLine("muse", "id", "mu", codes)).toBe(`swarm muse: ${codes ? "" : "mu "}waiting for messages (session id)`)
  })
}
