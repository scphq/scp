import { Database } from "bun:sqlite"
import { afterEach, expect, setDefaultTimeout, spyOn, test } from "bun:test"
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { GRACE } from "./chat-launches"
import { RelayClient } from "./client"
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
type Call = { id: number; method: string; params: { chats: (typeof end)[]; chat_sync?: boolean; method?: string; params?: Record<string, unknown> } }

async function fixture(provider = false, legacy = false, env?: BrokerOptions["env"]) {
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
  const control = { legacy, state: "starting", hold: false, delayReady: false, retryForward: false }
  hub.message = async (socket, text) => {
    const frame = JSON.parse(String(text)) as Call
    calls.push(frame)
    const respond = (result: unknown) => socket.send(JSON.stringify({ jsonrpc: "2.0", id: frame.id, result }))
    if (frame.method === "hello" && control.legacy) return receive(socket, JSON.stringify({ ...frame, params: { ...frame.params, chat_sync: false } }))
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
    bridge: { url: fake.url, machine: "desk", token: "t", backoff: { minMs: 10, maxMs: 20 } },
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
  const source = (await (await client()).hello({ claim: { handle: "lead", harness: "codex" } })).endpoint!.id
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
    pid: () => Number(readFileSync(join(dir, "pid"), "utf8")),
    dir,
    db,
    calls,
    control,
    forwarded,
    local,
    logs,
    pending,
    client,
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
    const f = await fixture(false, false, { SCP_TEST_HOOKS: hooks, SCP_TEST_CHAT_GRACE_MS: raw })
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
  const f = await fixture(false, false, { SCP_TEST_HOOKS: "1", SCP_TEST_CHAT_GRACE_MS: "1000" })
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
