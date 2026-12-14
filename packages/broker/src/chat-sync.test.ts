import { Database } from "bun:sqlite"
import { afterEach, expect, setDefaultTimeout, spyOn, test } from "bun:test"
import { appendFileSync, existsSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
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

  await tool.request("event", { kind: "tool", session_id: "other" })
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

test("an ordinary obj_forward follows a replacement socket while the outbox flushes", async () => {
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
    const calls = Promise.allSettled([
      f.bridge.objForward!(f.source, "obj_spaces", {}),
      f.bridge.objForward!(f.source, "obj_chat_state", ready, { launcher: { link: f.bridge.chatSync!()! } }),
    ])
    f.fake.drop("ada", "desk")
    await until(() => f.calls.filter((c) => c.method === "subscribe").length === 3 && f.bridge.status().connected)
    f.db.exec("DELETE FROM outbox")
    retry()!()
    const [ordinary, pinned] = await calls
    expect(pinned).toMatchObject({ status: "rejected", reason: { code: "unavailable" } })
    expect(ordinary).toEqual({ status: "fulfilled", value: {} })
    expect(f.forwarded).toEqual([{}])
  } finally {
    timers.mockRestore()
  }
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
