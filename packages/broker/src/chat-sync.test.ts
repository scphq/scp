import { Database } from "bun:sqlite"
import { afterEach, expect, setDefaultTimeout, spyOn, test } from "bun:test"
import { appendFileSync, existsSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { RelayError } from "@scp-dev/core"
import type { BridgeConfig } from "./bridge"
import { GRACE } from "./chat-launches"
import { RelayClient } from "./client"
import { ProcessReader } from "./process-key"
import { type BrokerOptions, startBroker } from "./server"
import { startFakeHubServer } from "./testing"

setDefaultTimeout(45_000)

const cleanups: (() => void | Promise<void>)[] = []
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn()
})

async function until(check: () => boolean) {
  const end = Date.now() + 20_000
  while (!check()) {
    if (Date.now() > end) throw new Error("chat event timed out")
    await Bun.sleep(5)
  }
}

function clock() {
  let time = 0
  const timers = new Map<() => void, number>()
  return {
    now: () => time,
    next: () => Math.min(...timers.values()) - time,
    after(ms: number, fn: () => void) {
      timers.set(fn, time + ms)
      return () => timers.delete(fn)
    },
    elapse(ms: number) {
      time += ms
    },
    advance(ms: number) {
      this.elapse(ms)
      for (const [fn, at] of [...timers]) if (at <= time && timers.delete(fn)) fn()
    },
  }
}

const start = { chat: "chat_fullabcdef", chat_endpoint: "chat-abcdef", endpoint: "ada/desk/lead", seed: "private seed", token: "private token" }
const ready = { chat: start.chat, state: "ready", token: start.token }
const end = { chat: start.chat, endpoint: start.chat_endpoint }
type Mirror = { address: string; kind: string; chat_source?: { rev: string; harness: string; modes: string[] } | null }
type Call = {
  id: number
  method: string
  params: {
    from?: string
    endpoints?: Mirror[]
    chats: (typeof end)[]
    chat_sync?: boolean
    chat_sources?: boolean
    method?: string
    params?: Record<string, unknown>
  }
}

async function fixture(provider = false, legacy = false, sources = false, env?: BrokerOptions["env"]) {
  const fake = startFakeHubServer({ tokens: { t: { user: "ada", tokenId: "tok" } } })
  cleanups.push(() => fake.stop())
  const dir = mkdtempSync(join(tmpdir(), "scp-sync-"))
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }))
  const hub = fake.hub("ada")
  const receive = hub.message.bind(hub)
  const calls: Call[] = []
  const forwarded: Record<string, unknown>[] = []
  const local: string[] = []
  const pending: ((result: unknown) => void)[] = []
  const mirror = ["*"]
  const control = { legacy, state: "starting", hold: false, delayReady: false, retryForward: false, dropFailure: false, change: "" }
  hub.message = async (socket, text) => {
    const frame = JSON.parse(String(text)) as Call
    calls.push(frame)
    const respond = (result: unknown) => socket.send(JSON.stringify({ jsonrpc: "2.0", id: frame.id, result }))
    if (frame.method === "hello") {
      if (control.change === "human") mirror[0] = "*"
      const send = socket.send.bind(socket)
      socket.send = (text) => {
        const reply = JSON.parse(text)
        if (reply.id === frame.id && reply.result) {
          if (control.change === "account") reply.result.account = "other"
          if (control.change === "binding") reply.result.grant_maps.binding = `b_${"0".repeat(32)}`
          if (control.change === "capability") reply.result.capabilities = ["objectives"]
          socket.send = send
          return send(JSON.stringify(reply))
        }
        return send(text)
      }
      return receive(
        socket,
        JSON.stringify({ ...frame, params: { ...frame.params, chat_sync: !control.legacy, chat_sources: sources && frame.params.chat_sources } }),
      )
    }
    if (frame.method === "forward" && control.retryForward) {
      const error = { message: "retry", data: { code: "rate_limited", retry_after: 123 } }
      socket.send(JSON.stringify({ jsonrpc: "2.0", id: frame.id, error }))
      return
    }
    if (frame.method === "obj_chat_sync") {
      if (control.hold) pending.push(respond)
      else respond({ states: frame.params.chats.map(() => control.state) })
      return
    }
    if (frame.method === "obj_forward") {
      const params = frame.params.params!
      forwarded.push(params)
      if (control.dropFailure && params.state === "failed") {
        control.dropFailure = false
        fake.drop("ada", "desk")
        return
      }
      if (control.delayReady && params.state === "ready") pending.push(respond)
      else respond({ state: params.state })
      return
    }
    return receive(socket, text)
  }
  const time = clock()
  const logs: string[] = []
  const options: BrokerOptions = {
    dir,
    env,
    idleMs: 0,
    log: (msg) => logs.push(msg),
    policyPath: join(dir, "policy"),
    bridge: { url: fake.url, mirror, machine: "desk", token: "t", backoff: { minMs: 10, maxMs: 20 } },
    chatClock: time,
    now: () => 1_800_000_000_000 + time.now(),
    objChatCommand: [
      process.execPath,
      "--no-env-file",
      "-e",
      `import { appendFileSync, existsSync, writeFileSync } from "node:fs"
       process.chdir(process.env.SCP_DIR)
       writeFileSync("input", await Bun.stdin.text())
       process.on("SIGTERM", () => { writeFileSync("stopped", "yes"); if (!existsSync("ignore")) process.exit(0) })
       writeFileSync("pid", String(process.pid))
       appendFileSync("runs", "run\\n")
       setInterval(() => { if (!existsSync("runs") || existsSync("finish")) process.exit(0) }, 100)`,
    ],
    ...(provider
      ? {
          objectivesProvider: {
            name: "test",
            capabilities: () => [],
            limits: () => ({}),
            call: async (_caller, method) => {
              local.push(method)
              return {}
            },
          },
        }
      : {}),
  }
  let broker = await startBroker(options)
  cleanups.push(() => broker.stop())
  await until(() => !!broker.bridge?.status().connected)
  const client = async () => {
    const c = await RelayClient.connect(broker.socket)
    cleanups.push(() => c.close())
    return c
  }
  const agent = await client()
  const source = (await agent.hello({ claim: { handle: "lead", harness: "codex", cwd: dir } })).endpoint!.id
  const db = new Database(join(dir, "relay.db"))
  cleanups.push(() => db.close())
  const row = () =>
    db.query("SELECT * FROM broker_chat_launches WHERE chat = ?").get(start.chat) as {
      state: string
      stopped_at: number | null
      endpoint_id: string | null
    } & Record<string, unknown>
  const notify = (method: string, params: object) => fake.sockets("ada")[0]!.send(JSON.stringify({ jsonrpc: "2.0", method, params }))
  const launch = () => notify("obj_chat", start)
  const stop = () => notify("obj_chat_end", end)
  const input = join(dir, "input")
  const runs = join(dir, "runs")
  const launched = async () => {
    launch()
    await until(() => existsSync(runs))
    return JSON.parse(readFileSync(input, "utf8"))
  }
  const bind = async () => {
    const launcher = await client()
    const hello = await launcher.hello({ claim: { handle: end.endpoint, harness: "obj-chat", exact: true, labels: { obj_chat: end.chat } } })
    expect(await launcher.request("obj_chat_state", ready)).toMatchObject({ state: "ready" })
    control.state = "ready"
    return { launcher, hello }
  }
  const restart = async () => {
    await broker.stop()
    calls.length = 0
    broker = await startBroker(options)
    await until(() => !!broker.bridge?.status().connected)
  }
  const syncs = () => calls.filter((c) => c.method === "obj_chat_sync").map((c) => c.params.chats)
  return {
    fake,
    bridge: broker.bridge!,
    core: broker.core,
    mirror,
    pid: () => Number(readFileSync(join(dir, "pid"), "utf8")),
    dir,
    db,
    command: options.objChatCommand!,
    calls,
    control,
    forwarded,
    local,
    logs,
    pending,
    client,
    agent,
    source,
    runs,
    time,
    row,
    notify,
    launch,
    stop,
    launched,
    bind,
    restart,
    syncs,
  }
}

test("chat_sync defaults to a minute and only accepts a positive test grace with hooks enabled", async () => {
  expect(GRACE).toBe(60_000)
  for (const [hooks, raw, grace] of [
    [undefined, "1000", GRACE],
    ["0", "1000", GRACE],
    ["1", "0", GRACE],
    ["1", "-1", GRACE],
    ["1", "1.5", GRACE],
    ["1", "1e3", GRACE],
    ["1", "2147483648", GRACE],
    ["1", "1000", 1000],
  ] as const) {
    const f = await fixture(false, false, false, { SCP_TEST_HOOKS: hooks, SCP_TEST_CHAT_GRACE_MS: raw })
    f.control.hold = true
    f.launch()
    await until(() => !!f.pending.length)
    f.time.advance(grace - 1)
    expect(f.row().state).toBe("active")
    f.time.advance(1)
    expect(f.row().state).toBe("stopped")
  }
})

test("chat_sync shortens reconciliation and expiry for a bound launcher", async () => {
  const f = await fixture(false, false, false, { SCP_TEST_HOOKS: "1", SCP_TEST_CHAT_GRACE_MS: "1000" })
  await f.launched()
  await f.bind()
  f.control.hold = true
  expect(f.time.next()).toBe(500)
  f.time.advance(500)
  await until(() => !!f.pending.length)
  f.time.advance(499)
  expect(f.row().state).toBe("active")
  f.time.advance(1)
  expect(f.row().state).toBe("stopped")
})

async function reporting(sync = true) {
  const f = await fixture(false, !sync, true)
  expect(f.calls[0]!.params.chat_sources).toBe(true)
  const mirrors = () => f.calls.flatMap((c) => c.params.endpoints ?? []).filter((v) => v.address.endsWith("/lead"))
  await until(() => mirrors().length > 0)
  const latest = () => mirrors().at(-1)?.chat_source
  expect(latest()).toBeNull()
  const path = join(f.dir, "private-session.jsonl")
  writeFileSync(path, "history\n")
  const event = () => f.agent.request("event", { kind: "tool", session_id: "private-session", transcript_path: path })
  await event()
  await until(() => !!latest())
  const rev = latest()!.rev
  expect(latest()).toEqual({ harness: "codex", modes: ["seeded"], rev: expect.stringMatching(/^[0-9a-f]{32}$/) })
  return { ...f, mirrors, latest, path, event, rev, launch: () => f.notify("obj_chat", { ...start, mode: "seeded", source_rev: rev }) }
}

test("chat sources turn off on relink without objectives.chat even when echoed", async () => {
  const f = await reporting()
  const count = f.mirrors().length
  f.control.change = "capability"
  f.fake.drop("ada", "desk")
  await until(() => f.mirrors().length > count && f.bridge.status().connected)
  expect(f.mirrors().at(-1)).not.toHaveProperty("chat_source")
})

for (const change of ["binding", "account"]) {
  test(`chat sources drop a failed-state retry after a change of ${change}`, async () => {
    const f = await reporting()
    f.control.change = change
    f.control.dropFailure = true
    f.notify("obj_chat", { ...start, mode: "fork", source_rev: f.rev })
    await until(() => f.calls.filter((c) => c.method === "subscribe").length === 2)
    expect(f.forwarded).toHaveLength(1)
  })
}

test("chat sources skip launcher checks on unchanged hook events", async () => {
  const f = await reporting()
  const command = f.command[0]
  let checks = 0
  Object.defineProperty(f.command, 0, {
    get() {
      checks++
      return command
    },
  })
  await f.event()
  expect(checks).toBe(0)
  f.time.advance(61_000)
  f.bridge.expire!()
  expect(checks).toBeGreaterThan(0)
})

test("chat sources mirror only launchable modes and rotate on source changes, invalidation and relink", async () => {
  const f = await reporting()
  const flush = async () => expect(await f.bridge.mirrorNow!([f.source])).toBe(true)
  const count = f.mirrors().length
  appendFileSync(f.path, "more\n")
  await f.event()
  await flush()
  expect(f.mirrors()).toHaveLength(count + 1)
  expect(f.latest()!.rev).toBe(f.rev)
  writeFileSync(`${f.path}.new`, "replacement")
  renameSync(`${f.path}.new`, f.path)
  f.time.advance(61_000)
  f.bridge.expire!()
  await until(() => f.latest()?.rev !== f.rev)
  const replacement = f.latest()!.rev
  f.db.run("UPDATE endpoints SET harness = 'claude-code' WHERE id = ?", [f.source])
  await flush()
  expect(f.latest()).toMatchObject({ harness: "claude-code", modes: ["fork", "seeded"] })
  expect(f.latest()!.rev).not.toBe(replacement)
  writeFileSync(f.path, "")
  await flush()
  expect(f.latest()?.modes).toEqual(["fork"])
  writeFileSync(f.path, "restored")
  f.db.run("UPDATE endpoints SET harness_session = NULL WHERE id = ?", [f.source])
  await flush()
  expect(f.latest()?.modes).toEqual(["seeded"])
  const revive = JSON.stringify({ harness: "claude", session: "revived", cwd: f.dir, argv: ["never-run"] })
  f.db.run("UPDATE endpoints SET wake_ref = ?, hibernate = 'spawn', revive = 'spawn' WHERE id = ?", [revive, f.source])
  await flush()
  expect(f.latest()).toMatchObject({ harness: "claude", modes: ["fork"] })
  const previous = f.latest()!.rev
  f.db.run("UPDATE endpoints SET harness_session = 'other', harness = 'codex' WHERE id = ?", [f.source])
  await flush()
  expect(f.latest()).toBeNull()
  f.db.run("UPDATE endpoints SET harness_session = NULL WHERE id = ?", [f.source])
  await flush()
  expect(f.latest()!.rev).not.toBe(previous)
  const before = f.latest()!.rev
  f.fake.drop("ada", "desk")
  await until(() => f.latest()?.rev !== before && f.bridge.status().connected)
  expect(f.latest()?.modes).toEqual(["fork"])
  expect(JSON.stringify(f.mirrors())).not.toMatch(/revived|never-run|private-session|jsonl|peek/)
  expect(f.calls.flatMap((c) => c.params.endpoints ?? []).find((v) => v.kind === "human")).not.toHaveProperty("chat_source")
})

test("a Codex session with peek turns needs its own transcript to offer seeded hub chats", async () => {
  const f = await fixture(false, false, true)
  const latest = () => f.calls.flatMap((c) => c.params.endpoints ?? []).findLast((v) => v.address.endsWith("/lead"))?.chat_source
  const event = { kind: "tool", session_id: "cx-session" }
  await f.agent.request("event", event)
  await f.agent.request("peek_set", { level: "on" })
  expect(f.core.peekTurn(f.source, { role: "user", text: "before" })).toEqual({ stored: true })
  expect(f.core.objLocalSource(f.source, true)).toMatchObject({ session: event.session_id, transcript: null })
  expect(await f.bridge.mirrorNow!([f.source])).toBe(true)
  expect(latest()).toBeNull()

  const path = join(f.dir, "cx-session.jsonl")
  writeFileSync(path, "history\n")
  await f.agent.request("event", { ...event, transcript_path: path })
  await until(() => !!latest())
  expect(latest()).toMatchObject({ harness: "codex", modes: ["seeded"] })
})

test("chat sources require a supported harness, available launcher and cwd, and readable history for a seed", async () => {
  const f = await reporting()
  const flush = async () => expect(await f.bridge.mirrorNow!([f.source])).toBe(true)
  for (const harness of ["cli", "codex-desktop", "claudelike"]) {
    f.db.run("UPDATE endpoints SET harness = ? WHERE id = ?", [harness, f.source])
    await flush()
    expect(f.latest()).toBeNull()
  }
  f.db.run("UPDATE endpoints SET harness = 'codex', cwd = ? WHERE id = ?", [f.path, f.source])
  await flush()
  expect(f.latest()).toBeNull()
  f.db.run("UPDATE endpoints SET cwd = ? WHERE id = ?", [f.dir, f.source])
  f.command[0] = join(f.dir, "missing")
  await flush()
  expect(f.latest()).toBeNull()
  f.command[0] = process.execPath
  await flush()
  expect(f.latest()?.modes).toEqual(["seeded"])
  await f.agent.request("event", { kind: "tool", session_id: "only-an-id" })
  await until(() => f.latest() === null)
  expect(f.bridge.status().connected).toBe(true)
})

test("a live Claude session keeps its chat source revision across a time zone change", async () => {
  const f = await fixture(false, false, true)
  const pid = process.pid
  const key = process.platform === "linux" ? `pid:${pid}:b0000000000000000000000001-10` : `pid:${pid}:u1704067200`
  const sample = spyOn(ProcessReader.prototype, "sample").mockResolvedValue(new Map([[pid, { pid, key, seconds: 1704067200 }]]))
  cleanups.push(() => {
    sample.mockRestore()
  })
  const claim = (hour: string) => {
    const process = `pid:${pid}:Mon-Jan-1-${hour}:00:00-2024`
    return { handle: "tool", harness: "claude-code", process, session: process, harness_session: "one", cwd: f.dir }
  }
  const tool = await f.client()
  const id = (await tool.hello({ instance: "surface", claim: claim("02") })).endpoint!.id
  const event = { kind: "tool", session_id: "one", transcript_path: join(f.dir, "one.jsonl") }
  writeFileSync(event.transcript_path, "history\n")
  const reports = () => f.calls.flatMap((c) => c.params.endpoints ?? []).filter((v) => v.address.endsWith("/tool"))
  await tool.request("event", event)
  await until(() => !!reports().at(-1)?.chat_source)
  const source = reports().at(-1)!.chat_source!
  expect(source).toMatchObject({ harness: "claude-code", modes: ["fork", "seeded"] })
  const count = reports().length

  const hook = await f.client()
  const joined = await hook.hello({ transient: true, claim: { ...claim("01"), process_key: key, join_only: true } })
  expect(joined.endpoint?.id).toBe(id)
  await hook.request("event", event)
  await hook.request("event", { kind: "tool", session_id: "other" })
  expect(await f.bridge.mirrorNow!([id])).toBe(true)
  expect(
    reports()
      .slice(count)
      .map((v) => v.chat_source),
  ).toEqual([source])

  await tool.request("event", { kind: "session_start", summary: "clear", session_id: "other" })
  await until(() => reports().at(-1)?.chat_source?.rev !== source.rev)
  expect(reports().at(-1)?.chat_source?.modes).toEqual(["fork"])
})

test("a connecting claim withdraws the chat source of the hook row it leaves", async () => {
  const f = await fixture(false, false, true)
  await f.agent.request("event", { kind: "tool", session_id: "old" })
  f.agent.close()
  await until(() => f.db.query("SELECT id FROM endpoints WHERE id = ? AND connections = 0").get(f.source) !== null)
  const claim = { harness: "codex", process: `pid:${process.pid}:fixture`, session: "next-process", harness_session: "next", cwd: f.dir }
  const hook = await f.client()
  const hooks = await hook.hello({ transient: true, claim: { ...claim, handle: "app", derived: true } })
  expect(hooks.endpoint!.id).not.toBe(f.source)
  const path = join(f.dir, "next.jsonl")
  writeFileSync(path, "history\n")
  await hook.request("event", { kind: "tool", session_id: "next", transcript_path: path })
  const latest = () => f.calls.flatMap((c) => c.params.endpoints ?? []).findLast((v) => v.address.endsWith("/app"))?.chat_source
  await until(() => !!latest())

  const shim = await f.client()
  expect((await shim.hello({ claim: { ...claim, handle: "lead" } })).endpoint?.id).toBe(f.source)
  expect(await f.bridge.mirrorNow!([f.source])).toBe(true)
  expect(latest()).toBeNull()
})

test("chat sources rotate on rename and keep internal revisions out of the selected launcher's input", async () => {
  const f = await reporting(false)
  await f.agent.request("rename", { handle: "newlead" })
  const renamed = () => f.calls.flatMap((c) => c.params.endpoints ?? []).find((v) => v.address.endsWith("/newlead"))
  await until(() => !!renamed())
  const rev = renamed()!.chat_source!.rev
  expect(rev).not.toBe(f.rev)
  f.notify("obj_chat", { ...start, endpoint: "ada/desk/newlead", mode: "seeded", source_rev: rev })
  await until(() => existsSync(f.runs))
  const input = JSON.parse(readFileSync(join(f.dir, "input"), "utf8"))
  expect(input).toMatchObject({ harness: "codex", mode: "seeded", session: "private-session", transcript: f.path, source: f.source, cwd: f.dir })
  expect(input).not.toHaveProperty("source_rev")
  expect(input).not.toHaveProperty("chat_sync")
  f.stop()
})

test("chat sources retry a lost failed-state report on relink", async () => {
  const f = await reporting()
  f.control.dropFailure = true
  f.notify("obj_chat", { ...start, mode: "fork", source_rev: f.rev })
  await until(() => f.forwarded.length === 2)
  expect(f.forwarded[0]).toEqual({ chat: start.chat, state: "failed", reason: "chat source changed", token: start.token })
  expect(f.forwarded[1]).toEqual(f.forwarded[0])
  expect(f.logs.join(" ")).not.toContain(start.token)
  expect(existsSync(f.runs)).toBe(false)
})

test("chat sources use an empty fallback sender when the launch has no endpoint", async () => {
  const f = await reporting()
  f.mirror[0] = "kind:agent"
  f.notify("obj_chat", { ...start, endpoint: undefined, mode: "fork", source_rev: f.rev })
  await until(() => f.forwarded.length === 1)
  expect(f.calls.find((c) => c.method === "obj_forward")?.params.from).toBe("")
})

test("chat sources retry from the human inbox when it is mirrored again", async () => {
  const f = await reporting()
  f.mirror[0] = "kind:agent"
  f.control.change = "human"
  f.control.dropFailure = true
  f.notify("obj_chat", { ...start, mode: "fork", source_rev: f.rev })
  await until(() => f.forwarded.length === 2)
  expect(f.calls.filter((c) => c.method === "obj_forward").map((c) => c.params.from)).toEqual(["lead", ""])
})

test("chat sources recheck the file after sync and fail with the launch token without a child", async () => {
  const f = await reporting()
  f.control.hold = true
  f.launch()
  await until(() => !!f.pending.length)
  writeFileSync(f.path, "")
  f.pending.shift()!({ states: ["starting"] })
  await until(() => !!f.forwarded.length)
  expect(f.forwarded).toEqual([{ chat: start.chat, state: "failed", reason: "chat source changed", token: start.token }])
  expect(f.row().state).toBe("stopped")
  expect(f.latest()).toBeNull()
  expect(existsSync(f.runs)).toBe(false)
})

test("chat sources without sync enforce the revision, address, holder and mode", async () => {
  const f = await reporting(false)
  const launch = { ...start, mode: "seeded", source_rev: f.rev }
  for (const change of [{ source_rev: undefined }, { source_rev: "0".repeat(32) }, { endpoint: "ada/other/lead" }, { mode: "fork" }, {}]) {
    if (!Object.keys(change).length) f.db.run("UPDATE endpoints SET spawned_at = 1 WHERE id = ?", [f.source])
    const n = f.forwarded.length
    f.notify("obj_chat", { ...launch, chat: `chat_${n}abcdef`, ...change })
    await until(() => f.forwarded.length > n)
    expect(f.forwarded[n]).toMatchObject({ state: "failed", reason: "chat source changed", token: start.token })
  }
  expect(existsSync(f.runs)).toBe(false)
  expect(f.syncs()).toEqual([])
})

test("chat_sync reserves once before spawning, stores only identities and ignores a duplicate with a missing source", async () => {
  const f = await fixture()
  expect(f.calls[0]?.params.chat_sync).toBe(true)
  expect(await f.launched()).toMatchObject({ chat_sync: true, token: start.token })
  expect(f.syncs()).toEqual([[end]])
  expect(f.row()).toEqual({
    hub: f.fake.url,
    account: "ada",
    machine: "desk",
    chat: end.chat,
    source: f.source,
    endpoint: end.endpoint,
    state: "active",
    stopped_at: null,
    endpoint_id: null,
  })
  f.notify("obj_chat", { ...start, endpoint: "ada/desk/gone" })
  const { hello, launcher } = await f.bind()
  expect(f.row().endpoint_id).toBe(hello.endpoint!.id)
  expect(f.forwarded).toEqual([ready])
  expect(readFileSync(f.runs, "utf8")).toBe("run\n")
  expect(JSON.stringify(f.logs)).not.toContain("private")
  f.stop()
  await until(() => launcher.closed)
  expect(f.row().state).toBe("stopped")
})

test("chat_sync reservation failure reports failed with the launch token without spawning", async () => {
  const f = await fixture()
  f.db.exec("CREATE TRIGGER blocked BEFORE INSERT ON broker_chat_launches BEGIN SELECT RAISE(FAIL, 'full'); END")
  f.launch()
  await until(() => !!f.forwarded.length)
  expect(f.forwarded[0]).toMatchObject({ chat: end.chat, state: "failed", token: start.token })
  expect(existsSync(f.runs)).toBe(false)
})

test("chat_sync retries a short preflight with backoff and only starting admits a launch", async () => {
  const f = await fixture()
  f.control.hold = true
  f.launch()
  await until(() => !!f.pending.length)
  f.pending.shift()!({ states: [] })
  await until(() => f.time.next() === 1000)
  f.time.advance(1000)
  await until(() => !!f.pending.length)
  f.pending.shift()!({ states: ["bad"] })
  await until(() => f.time.next() === 2000)
  expect(existsSync(f.runs)).toBe(false)
  f.control.hold = false
  f.control.state = "ready"
  f.time.advance(2000)
  await until(() => f.row().state === "stopped")
  expect(f.syncs()).toHaveLength(3)
  expect(existsSync(f.runs)).toBe(false)
})

for (const state of ["stop", "unknown"]) {
  test(`chat_sync ${state} fences the launcher before the provider, even after restart, then expires with its route`, async () => {
    const f = await fixture(true)
    expect(await f.launched()).toHaveProperty("chat_sync", true)
    const { launcher } = await f.bind()
    const other = await f.client()
    await other.hello({ claim: { handle: "other", harness: "obj-chat", labels: { obj_chat: end.chat } } })
    f.control.state = state
    f.time.advance(30_000)
    await until(() => launcher.closed && existsSync(join(f.dir, "stopped")))
    const stopped = f.row().stopped_at
    expect(stopped).toBe(1_800_000_030_000)
    f.time.advance(1000)
    f.stop()
    expect(await other.request("whoami")).toMatchObject({ address: "local/other" })
    await expect(other.request("obj_chat_reply", { chat: end.chat, text: "late" })).rejects.toMatchObject({ code: "not_found" })
    await f.restart()
    const human = await f.client()
    await human.hello({ human: true, tty: true })
    await expect(human.request("obj_chat_state", ready)).rejects.toMatchObject({ code: "not_found" })
    expect(f.local).not.toContain("obj_chat_state")
    expect(f.local).not.toContain("obj_chat_reply")
    expect(f.row().stopped_at).toBe(stopped)
    f.time.advance(86_398_999)
    expect(f.row().state).toBe("stopped")
    f.time.advance(1)
    expect(f.row()).toBeNull()
    expect(f.db.query("SELECT value FROM obj_host_state WHERE key = ?").get(`hubchat:${end.chat}`)).toBeNull()
  })
}

test("chat_sync ignores a late ready after an end and closes no unbound lookalike", async () => {
  const f = await fixture()
  expect(await f.launched()).toHaveProperty("chat_sync", true)
  const other = await f.client()
  await other.hello({ claim: { handle: end.endpoint, harness: "obj-chat", labels: { obj_chat: end.chat } } })
  f.control.delayReady = true
  const call = other.request("obj_chat_state", ready)
  await until(() => !!f.pending.length)
  f.stop()
  await until(() => f.row().state === "stopped")
  f.pending.shift()!({ state: "ready" })
  await expect(call).rejects.toMatchObject({ code: "not_found" })
  expect(f.row().endpoint_id).toBeNull()
  expect(other.closed).toBe(false)
})

test("chat_sync reconciles on startup after mirror and before subscribe in batches, then every 30 s, without extending rebind grace", async () => {
  const f = await fixture()
  const insert = f.db.query("INSERT INTO broker_chat_launches VALUES (?, 'ada', 'desk', ?, 'chat-abcdef', ?, 'active', NULL, NULL)")
  for (let i = 0; i < 65; i++) insert.run(f.fake.url, `chat_${i}`, f.source)
  f.control.state = "ready"
  await f.restart()
  const methods = f.calls.map((c) => c.method)
  expect(methods.indexOf("mirror")).toBeLessThan(methods.indexOf("obj_chat_sync"))
  expect(methods.lastIndexOf("obj_chat_sync")).toBeLessThan(methods.indexOf("subscribe"))
  expect(f.syncs().map((batch) => batch.length)).toEqual([64, 1])
  f.time.advance(30_000)
  await until(() => f.syncs().length === 4)
  f.time.advance(30_000)
  expect(f.db.query("SELECT count(*) AS n FROM broker_chat_launches WHERE state = 'stopped'").get()).toEqual({ n: 65 })
})

test("chat_sync keeps a surviving launcher that rebinds within the minute and bounds a stalled link", async () => {
  const f = await fixture()
  expect(await f.launched()).toHaveProperty("chat_sync", true)
  const { hello } = await f.bind()
  await f.restart()
  f.time.advance(59_000)
  const back = await f.client()
  await back.hello({ resume: hello.token! })
  expect(await back.request("obj_chat_state", ready)).toEqual({ state: "ready" })
  f.control.hold = true
  f.time.advance(1000)
  expect(f.row().state).toBe("active")
  f.time.advance(59_000)
  await until(() => back.closed)
  expect(f.row().state).toBe("stopped")
})

test("chat_sync is scoped to the answering link, including a downgrade during preflight", async () => {
  const f = await fixture()
  expect(f.calls[0]?.params.chat_sync).toBe(true)
  f.control.hold = true
  f.launch()
  await until(() => !!f.pending.length)
  f.control.legacy = true
  f.fake.drop("ada", "desk")
  await until(() => f.calls.filter((c) => c.method === "subscribe").length === 2)
  f.pending.shift()!({ states: ["starting"] })
  f.time.advance(60_000)
  expect(f.syncs()).toEqual([[end]])
  expect(f.row().state).toBe("stopped")
  expect(existsSync(f.runs)).toBe(false)
})

test("a legacy chat never enters chat_sync after upgrade", async () => {
  const f = await fixture(false, true)
  expect(f.calls[0]?.params.chat_sync).toBe(true)
  expect(await f.launched()).not.toHaveProperty("chat_sync")
  f.control.legacy = false
  f.fake.drop("ada", "desk")
  await until(() => f.calls.filter((c) => c.method === "subscribe").length === 2)
  f.time.advance(60_000)
  expect(f.syncs()).toEqual([])
  expect(f.row()).toBeNull()
  f.stop()
})

test("SIGKILL is clean only for a legacy launcher", async () => {
  for (const legacy of [true, false]) {
    const f = await fixture(false, legacy)
    await f.launched()
    process.kill(f.pid(), "SIGKILL")
    await until(() => f.forwarded.length > 0)
    expect(f.forwarded[0]).toMatchObject({ chat: start.chat, state: "failed", token: start.token })
    expect(f.forwarded[0]?.clean).toBe(legacy ? true : undefined)
  }
})

test("chat_sync expiry reports failure and gives a TERM-ignoring launcher ten seconds before KILL", async () => {
  const f = await fixture()
  writeFileSync(join(f.dir, "ignore"), "")
  await f.launched()
  const pid = f.pid()
  f.time.advance(60_000)
  await until(() => existsSync(join(f.dir, "stopped")) && f.forwarded.length > 0)
  expect(f.forwarded).toEqual([{ chat: start.chat, state: "failed", reason: "chat confirmation timed out", token: start.token }])
  expect(f.row().state).toBe("stopped")
  expect(f.time.next()).toBe(10_000)
  f.time.advance(9999)
  expect(process.kill(pid, 0)).toBe(true)
  f.time.advance(1)
  await until(() => {
    try {
      process.kill(pid, 0)
      return false
    } catch (error) {
      return (error as NodeJS.ErrnoException).code === "ESRCH"
    }
  })
  expect(f.forwarded).toHaveLength(1)
})

test("chat_sync reports expiry when the launcher exits before the watchdog runs", async () => {
  const f = await fixture()
  await f.launched()
  f.time.elapse(60_001)
  writeFileSync(join(f.dir, "finish"), "")
  await until(() => f.forwarded.length > 0)
  f.time.advance(0)
  expect(f.row().state).toBe("stopped")
  expect(f.forwarded).toEqual([{ chat: start.chat, state: "failed", reason: "chat confirmation timed out", token: start.token }])
})

for (const method of ["obj_chat_state", "obj_chat_reply"]) {
  test(`chat_sync refuses a batched ${method} for a reserved chat before forwarding`, async () => {
    const f = await fixture(true)
    await f.launched()
    const human = await f.client()
    await human.hello({ human: true, tty: true })
    const params = method === "obj_chat_state" ? ready : { chat: end.chat, text: "late" }
    await expect(human.request("obj_batch", { ops: [{ method, params }] })).rejects.toMatchObject({ code: "invalid_params" })
    expect(f.local).not.toContain("obj_batch")
    expect(f.forwarded).toEqual([])
  })
}

test("a legacy hub chat with a missing source keeps its provider routing hint", async () => {
  const f = await fixture(true, true)
  f.notify("obj_chat", { ...start, endpoint: "ada/desk/gone" })
  await until(() => f.forwarded.length > 0)
  expect(f.forwarded[0]).toMatchObject({ state: "failed", reason: "the agent is not on this machine" })
  expect(f.db.query("SELECT value FROM obj_host_state WHERE key = ?").get(`hubchat:${end.chat}`)).toEqual({ value: "1" })
})

async function delayedOutbox() {
  const f = await fixture()
  const timers = spyOn(globalThis, "setTimeout")
  try {
    f.control.retryForward = true
    f.db
      .query(
        `INSERT INTO outbox (hub, account, machine, from_ep, client_id, params, thread, hop, created_at, expires_at)
         VALUES (?, 'ada', 'desk', ?, 'queued', '{"to":"ada/other/lead","text":"queued"}', 'thread', 0, ?, ?)`,
      )
      .run(f.fake.url, f.source, Date.now(), Date.now() + 300_000)
    f.fake.drop("ada", "desk")
    const retry = () => timers.mock.calls.find(([, ms]) => ms === 123_000)?.[0]
    await until(() => !!retry())
    return { f, retry: retry()! }
  } finally {
    timers.mockRestore()
  }
}

test("A replacement fences ordinary objectives and launchers while the outbox flushes", async () => {
  const { f, retry } = await delayedOutbox()
  const calls = Promise.allSettled([
    f.bridge.objForward!(f.source, "obj_spaces", {}),
    f.bridge.objForward!(f.source, "obj_chat_state", ready, { launcher: { link: f.bridge.chatSync!()! } }),
  ])
  f.fake.drop("ada", "desk")
  await until(() => f.calls.filter((c) => c.method === "subscribe").length === 3 && f.bridge.status().connected)
  f.db.exec("DELETE FROM outbox")
  retry()
  const [ordinary, pinned] = await calls
  expect(pinned).toMatchObject({ status: "rejected", reason: { code: "unavailable" } })
  expect(ordinary).toMatchObject({ status: "rejected", reason: { code: "unavailable" } })
  expect(f.forwarded).toEqual([])
  expect(await f.bridge.objForward!(f.source, "obj_spaces", {})).toEqual({})
  expect(f.forwarded).toEqual([{}])
})

test("objective call is cancelled on stop without waiting for the outbox timer", async () => {
  const { f } = await delayedOutbox()
  const call = Promise.allSettled([f.bridge.objForward!(f.source, "obj_spaces", {})])
  await f.bridge.stop()
  expect(await Promise.race([call, Bun.sleep(200)])).toMatchObject([{ status: "rejected", reason: { code: "unavailable" } }])
  expect(f.forwarded).toEqual([])
})

test("chat_sync fences a confirmed exit and a delayed duplicate through marker expiry", async () => {
  const f = await fixture()
  expect(await f.launched()).toHaveProperty("chat_sync", true)
  writeFileSync(join(f.dir, "finish"), "")
  await until(() => f.forwarded.length > 0)
  expect(f.row().state).toBe("stopped")
  expect(f.forwarded[0]).toMatchObject({ chat: start.chat, state: "failed", clean: true, token: start.token })
  f.launch()
  f.control.state = "unknown"
  const human = await f.client()
  await human.hello({ human: true, tty: true })
  await expect(human.request("obj_chat_state", ready)).rejects.toMatchObject({ code: "not_found" })
  expect(f.syncs()).toHaveLength(1)
  f.time.advance(86_400_000)
  expect(f.row()).toBeNull()
  f.launch()
  await until(() => f.syncs().length === 2 && f.row().state === "stopped")
  expect(readFileSync(f.runs, "utf8")).toBe("run\n")
})

test("chat_sync drops late starting after an immediate end and never routes its private RPC to a provider", async () => {
  const f = await fixture(true)
  expect(f.calls[0]?.params.chat_sync).toBe(true)
  const human = await f.client()
  await human.hello({ human: true, tty: true })
  await expect(human.request("obj_chat_sync", { chats: [end] })).rejects.toMatchObject({ code: "method_not_found" })
  await expect(human.request("obj_batch", { ops: [{ method: "obj_chat_sync", params: { chats: [end] } }] })).rejects.toMatchObject({ code: "method_not_found" })
  expect(f.local).not.toContain("obj_chat_sync")
  expect(f.local).not.toContain("obj_batch")
  f.control.hold = true
  f.launch()
  await until(() => !!f.pending.length)
  f.stop()
  await until(() => f.row().state === "stopped")
  f.pending.shift()!({ states: ["starting"] })
  await expect(human.request("obj_chat_state", ready)).rejects.toMatchObject({ code: "not_found" })
  expect(existsSync(f.runs)).toBe(false)
})

test("chat_sync refuses a mismatched endpoint and cannot close a new holder of the handle", async () => {
  const f = await fixture()
  expect(await f.launched()).toHaveProperty("chat_sync", true)
  const { hello, launcher } = await f.bind()
  f.notify("obj_chat_end", { ...end, endpoint: "chat-000000" })
  expect(await launcher.request("obj_chat_state", ready)).toEqual({ state: "ready" })
  f.db.query("UPDATE endpoints SET handle = 'moved' WHERE id = ?").run(hello.endpoint!.id)
  const other = await f.client()
  await other.hello({ claim: { handle: end.endpoint, harness: "obj-chat", exact: true, labels: { obj_chat: end.chat } } })
  await expect(other.request("obj_chat_state", ready)).rejects.toMatchObject({ code: "not_found" })
  f.stop()
  await until(() => f.row().state === "stopped")
  expect(await other.request("whoami")).toMatchObject({ address: "local/chat-abcdef" })
})

const reviewParts = ["objectives", "objectives.wake", "objectives.reviews"]

async function objectiveLink(hello: Record<string, unknown> = {}, hold = "", config: Partial<BridgeConfig> = {}) {
  const dir = mkdtempSync(join(tmpdir(), "scp-link-"))
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }))
  const account = crypto.randomUUID()
  const calls: { method: string; params: Record<string, unknown> }[] = []
  const replies: ((error?: object) => void)[] = []
  const control = { hold, fail: "", error: undefined as object | undefined }
  let link!: Link
  class Link extends EventTarget {
    readyState = 1
    constructor() {
      super()
      link = this
      queueMicrotask(() => this.dispatchEvent(new Event("open")))
    }
    receive(frame: object) {
      this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ jsonrpc: "2.0", ...frame }) }))
    }
    send(text: string) {
      const frame = JSON.parse(text) as { id: number; method: string; params: Record<string, unknown> }
      calls.push(frame)
      if (frame.method === control.fail) throw new Error("write failed")
      const result = frame.method === "hello" ? { account, endpoints: [], capabilities: reviewParts, ...hello } : {}
      const answer = (data?: object) => this.receive({ id: frame.id, ...(data ? { error: { message: "refused", data } } : { result }) })
      if (frame.method === control.hold) replies.push(answer)
      else answer(frame.method === "obj_forward" ? control.error : undefined)
    }
    close(code = 1000) {
      this.readyState = 3
      this.dispatchEvent(Object.assign(new Event("close"), { code }))
    }
  }
  const broker = await startBroker({
    dir,
    policyPath: join(dir, "policy"),
    idleMs: 0,
    log: () => {},
    bridge: {
      url: "http://127.0.0.1",
      machine: "m",
      token: "t",
      webSocket: Link as unknown as BridgeConfig["webSocket"],
      fetch: async () => new Response(null, { status: 404 }),
      ...config,
    },
  })
  cleanups.push(() => broker.stop())
  const { core, bridge } = broker
  await until(() => bridge!.status().connected || !!replies.length || link.readyState === 3)
  const human = core.humanId()
  const forward = (from = human) => bridge!.objForward!(from, "obj_spaces", {})
  const sent = () => calls.filter((c) => c.method === "obj_forward").map((c) => c.params)
  const claim = (handle: string) => core.claim({ handle, harness: "test" }).endpoint.id
  return { broker, core, bridge: bridge!, account, calls, replies, control, link, human, forward, sent, claim }
}

test("objective route waits for setup deltas and expires with the socket", async () => {
  const f = await objectiveLink({}, "subscribe")
  expect(f.bridge.objectives!()).toBe(false)
  f.control.hold = "mirror"
  f.bridge.changed(f.human)
  f.replies.shift()!()
  await Bun.sleep(0)
  expect(f.bridge.status().connected).toBe(false)
  f.replies.shift()!()
  await until(() => f.bridge.status().connected)
  const route = f.bridge.objectiveRoute!()!
  expect(route.account).toBe(f.account)
  expect(route.has("objectives.reviews")).toBe(true)
  f.bridge.relink()
  expect(f.bridge.objectiveRoute!()).toBe(route)
  f.link.receive({ method: "revoked", params: {} })
  expect(f.bridge.objectives!()).toBe(false)
  expect(route.has("objectives")).toBe(false)
  await expect(f.forward()).rejects.toMatchObject({ code: "unavailable" })
})

test("objective handshake ignores a late watch reply after revocation", async () => {
  const f = await objectiveLink({}, "watch")
  f.link.receive({ method: "revoked", params: {} })
  f.replies.shift()!()
  await Bun.sleep(0)
  expect(f.calls.map((c) => c.method)).toEqual(["hello", "mirror", "watch"])
  expect(f.bridge.status().connected).toBe(false)
})

test("objective route rejects an unusable account or the wrong machine", async () => {
  for (const hello of [{ account: "a/b" }, { machine: "other" }]) {
    const f = await objectiveLink(hello)
    expect(f.bridge.status().connected).toBe(false)
    expect(f.calls.map((c) => c.method)).toEqual(["hello"])
  }
})

test("objective route requires fresh base, wake and review parts and discards malformed bindings", async () => {
  for (const hello of [
    { capabilities: ["objectives.reviews", "objectives.wake"] },
    { capabilities: "objectives" },
    { capabilities: ["objectives", "objectives.reviews", 1] },
    { grant_maps: { version: 1, binding: "bad" } },
  ]) {
    const f = await objectiveLink(hello)
    const base = !hello.capabilities || (Array.isArray(hello.capabilities) && hello.capabilities.includes("objectives"))
    await expect(f.bridge.objForward!(f.human, "obj_reviews", {})).rejects.toMatchObject({ code: base ? "method_not_found" : "unavailable" })
    expect(f.sent()).toEqual([])
    if (base) expect(await f.forward()).toEqual({})
  }
})

test("objective route checks legacy options in batch order without matching search text or metadata", async () => {
  const f = await objectiveLink({ capabilities: ["objectives"] })
  const call = (method: string, params: Record<string, unknown>) => f.bridge.objForward!(f.human, method, params)
  for (const method of ["obj_reviews", "obj_review_request", "obj_review_decide"]) {
    await expect(call(method, {})).rejects.toMatchObject({ code: "method_not_found" })
  }
  for (const op of [
    { method: "obj_get", params: { reviews: false } },
    { method: "obj_items", params: { reviews: null } },
    { method: "obj_space_create", params: { settings: { review: null } } },
    { method: "obj_space_update", params: { set: { settings: { review: {} } } } },
    { method: "obj_items", params: { filter: "-review:approved" } },
    { method: "obj_put", params: { type: "view", filter: { not: { and: [{ or: [{ field: "reviewer", op: "null" }] }] } } } },
  ]) {
    await expect(
      call("obj_batch", { ops: [{ method: "obj_update", params: { status: "in_review" } }, op, { method: "obj_review_request" }] }),
    ).rejects.toMatchObject({ code: "invalid_params", detail: { op: 1 } })
  }
  expect(f.sent()).toEqual([])
  expect(await call("obj_items", { filter: '"review:approved"', view: "decisions" })).toEqual({})
  expect(await call("obj_put", { type: "link", meta: { review: true } })).toEqual({})
})

test("objective sender follows the same holder through a rename and reversed mirror replies", async () => {
  const f = await objectiveLink()
  const id = f.claim("first")
  f.control.hold = "mirror"
  f.bridge.changed(id)
  const call = f.forward(id)
  f.core.rename({ kind: "endpoint", id, auth: "session" }, { handle: "next" })
  f.bridge.renamed(id, "first")
  f.bridge.changed(f.claim("first"))
  f.replies.pop()!()
  f.replies.pop()!()
  await Bun.sleep(0)
  expect(f.sent()).toEqual([])
  f.replies.pop()!()
  expect(await call).toEqual({})
  expect(f.sent()).toEqual([{ from: "next", method: "obj_spaces", params: {} }])
})

test("objective sender needs its own mirror and current holder even after a successful resync", async () => {
  const f = await objectiveLink()
  const id = f.claim("worker")
  await expect(f.forward(id)).rejects.toMatchObject({ code: "unavailable" })
  f.control.hold = "mirror"
  f.bridge.resync()
  const call = f.forward(id)
  const scope = f.core.mirrorScope.bind(f.core)
  const change = spyOn(f.core, "mirrorScope").mockImplementation((id) => ({ ...scope(id), incarnation: "replacement.0" }))
  try {
    f.replies.shift()!()
    await expect(call).rejects.toMatchObject({ code: "unavailable" })
    await expect(f.forward(id)).rejects.toMatchObject({ code: "unavailable" })
    expect(f.sent()).toEqual([])
  } finally {
    change.mockRestore()
  }
})

test("objective origin is verified after every chunk and new delta settles", async () => {
  const f = await objectiveLink()
  f.control.hold = "mirror"
  const mirrored = f.bridge.mirrorNow!(Array.from({ length: 33 }, (_, i) => f.claim(`w${i}`)))
  let checks = 0
  const result = Promise.allSettled([
    f.bridge.objForward!(
      f.human,
      "obj_update",
      {},
      {
        verify() {
          checks++
          throw new RelayError("unauthorized", "session ended")
        },
      },
    ),
  ])
  f.replies.shift()!()
  await until(() => !!f.replies.length)
  f.bridge.changed(f.human)
  f.replies.shift()!()
  expect(await mirrored).toBe(true)
  await Bun.sleep(0)
  expect(checks).toBe(0)
  f.replies.shift()!()
  expect(await result).toMatchObject([{ status: "rejected", reason: { code: "unauthorized" } }])
  expect(checks).toBe(1)
  expect(f.sent()).toEqual([])
})

test("objective route is withdrawn on a failed mirror even with another acknowledgement", async () => {
  const f = await objectiveLink()
  f.control.hold = "mirror"
  f.bridge.changed(f.human)
  f.bridge.resync()
  const call = f.forward()
  f.replies.shift()!({ code: "invalid_params" })
  f.replies.shift()!()
  await expect(call).rejects.toMatchObject({ code: "unavailable" })
  expect(f.bridge.objectives!()).toBe(false)
  expect(f.link.readyState).toBe(3)
  expect(f.sent()).toEqual([])
})

test("objective route is withdrawn on a local mirror failure, write failure or timeout", async () => {
  for (const failure of ["resync", "write", "timeout"]) {
    const f = await objectiveLink({}, "", { replyTimeoutMs: 100 })
    if (failure === "resync") {
      const candidates = spyOn(f.core, "mirrorCandidates").mockImplementationOnce(() => {
        throw new Error("cannot build")
      })
      try {
        f.bridge.resync()
      } finally {
        candidates.mockRestore()
      }
    } else {
      if (failure === "write") f.control.fail = "obj_forward"
      else f.control.hold = "obj_forward"
      await expect(f.forward()).rejects.toMatchObject({ code: "unavailable" })
    }
    expect(f.bridge.objectives!()).toBe(false)
  }
})

test("objective errors keep only public detail through the bridge and client", async () => {
  const f = await objectiveLink()
  const client = await RelayClient.connect(f.broker.socket)
  cleanups.push(() => client.close())
  await client.hello({ human: true, tty: true })
  for (const reason of ["review_required", "review_ineligible", "review_stale", "close_first", "reopen_first"]) {
    const detail = { reason, op: 0, version: 5 }
    f.control.error = { code: "scope_refused", retry_after: 0, ...detail, private: "hidden" }
    await expect(f.forward()).rejects.toMatchObject({ code: "scope_refused", retryAfterS: 0, detail })
    const error = await client.request("obj_spaces", { home: "org" }).catch((e) => e)
    if (!(error instanceof RelayError)) throw new Error("expected a refusal")
    expect(error.detail).toEqual(detail)
  }
  for (const [code, reason] of [
    ["scope_refused", "other"],
    ["not_found", "review_required"],
  ]) {
    f.control.error = { code, reason, op: -1, version: "1", retry_after: -2 }
    const error = await f.forward().catch((e) => e)
    if (!(error instanceof RelayError)) throw new Error("expected a refusal")
    expect(error.detail).toBeUndefined()
    expect(error.retryAfterS).toBeUndefined()
  }
})

async function pendingGrant() {
  const f = await objectiveLink({ grant_maps: { version: 1, binding: `b_${"0".repeat(32)}` } })
  const worker = f.claim("worker")
  const binding = f.core.objBridge!
  const due = spyOn(f.core, "objGrantDue").mockReturnValueOnce([
    {
      worker,
      holder: f.core.mirrorScope(worker).incarnation!.split(".")[0]!,
      op_id: crypto.randomUUID(),
      attempts: 0,
      expires_at: Date.now() + 60_000,
      target: binding.target!,
      spend: { granter: f.human, objective: { kind: "issue" }, title: "work" },
      answer: null,
    },
  ])
  cleanups.push(() => {
    due.mockRestore()
  })
  return { ...f, binding }
}

test("objective grant mirrors block user calls until acknowledged", async () => {
  const f = await pendingGrant()
  f.control.hold = "mirror"
  f.binding.drain()
  expect(f.replies).toHaveLength(1)
  const call = f.forward()
  expect(f.sent()).toEqual([])
  f.replies.shift()!()
  expect(await call).toEqual({})
  expect(f.calls.some((c) => c.method === "bridge_grant_map")).toBe(true)
})

test("objective grant mirror construction failure withdraws the route", async () => {
  const f = await pendingGrant()
  const scope = spyOn(f.core, "mirrorScope").mockImplementationOnce(() => {
    throw new Error("cannot build")
  })
  try {
    f.binding.drain()
    await expect(f.forward()).rejects.toMatchObject({ code: "unavailable" })
    expect(f.bridge.objectives!()).toBe(false)
    expect(f.sent()).toEqual([])
  } finally {
    scope.mockRestore()
  }
})

for (const step of ["call", "handshake"]) {
  test(`objective ${step} completes during a stream of unrelated deltas`, async () => {
    const f = await objectiveLink({}, step === "handshake" ? "subscribe" : "")
    const other = f.claim("other")
    f.control.hold = "mirror"
    f.bridge.changed(other)
    f.bridge.changed(other)
    const call = step === "call" ? Promise.allSettled([f.forward()]) : undefined
    if (!call) f.replies.shift()!()
    await Bun.sleep(0)
    const complete = () => (call ? f.sent().length === 1 : f.bridge.objectives!())
    expect(complete()).toBe(false)
    const advance = async () => {
      f.bridge.changed(other)
      f.replies.shift()!()
      await Bun.sleep(0)
      expect(f.replies).toHaveLength(2)
    }
    await advance()
    expect(complete()).toBe(false)
    await advance()
    expect(complete()).toBe(true)
    if (call) expect(await call).toEqual([{ status: "fulfilled", value: {} }])
    for (const reply of f.replies) reply()
  })
}

test("objective call waits for a later sender mirror and fails if it is refused", async () => {
  const f = await objectiveLink()
  f.control.hold = "mirror"
  f.bridge.changed(f.claim("other"))
  const result = Promise.allSettled([f.forward()])
  f.bridge.changed(f.human)
  f.replies.shift()!()
  expect(await Promise.race([result, Bun.sleep(0)])).toBeUndefined()
  expect(f.sent()).toEqual([])
  f.replies.shift()!({ code: "invalid_params" })
  expect(await result).toMatchObject([{ status: "rejected", reason: { code: "unavailable" } }])
  expect(f.bridge.objectiveRoute!()).toBeNull()
  expect(f.sent()).toEqual([])
})

test("objective call waits for every chunk of a pending mirror group for other endpoints", async () => {
  const f = await objectiveLink()
  f.control.hold = "mirror"
  const mirror = f.bridge.mirrorNow!(Array.from({ length: 33 }, (_, i) => f.claim(`w${i}`)))
  const call = f.forward()
  f.replies.shift()!()
  await until(() => !!f.replies.length)
  expect(f.sent()).toEqual([])
  f.replies.shift()!()
  expect(await mirror).toBe(true)
  expect(await call).toEqual({})
})

test("objective sender cannot use an excluded or absent full-sync row", async () => {
  const f = await objectiveLink({}, "", { mirror: ["ep:worker", "kind:human"] })
  const included = f.claim("worker")
  const excluded = f.claim("other")
  expect(await f.bridge.mirrorNow!([excluded])).toBe(false)
  await expect(f.forward(excluded)).rejects.toMatchObject({ code: "policy_refused" })
  expect(await f.bridge.mirrorNow!([included])).toBe(true)
  const candidates = spyOn(f.core, "mirrorCandidates").mockReturnValueOnce([f.core.whoami(f.human)])
  try {
    f.bridge.resync()
    await expect(f.forward(included)).rejects.toMatchObject({ code: "unavailable" })
    expect(f.sent()).toEqual([])
  } finally {
    candidates.mockRestore()
  }
  expect(await f.forward()).toEqual({})
})

test("objective reply stands if received before close and a lost reply is never retried", async () => {
  for (const answered of [false, true]) {
    const f = await objectiveLink({}, "", { backoff: { minMs: 10, maxMs: 20 } })
    f.control.hold = "obj_forward"
    const call = Promise.allSettled([f.forward()])
    if (answered) f.replies.shift()!()
    f.link.close(4001)
    const [result] = await call
    if (answered) expect(result).toEqual({ status: "fulfilled", value: {} })
    else expect(result).toMatchObject({ status: "rejected", reason: { code: "unavailable" } })
    expect(f.bridge.objectives!()).toBe(false)
    await until(() => f.bridge.status().connected)
    expect(f.sent()).toHaveLength(1)
  }
})
