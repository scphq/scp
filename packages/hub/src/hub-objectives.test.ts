// biome-ignore-all lint/suspicious/noExplicitAny: JSON-RPC results and frames are untyped wire data
import { Database } from "bun:sqlite"
import { expect, setSystemTime, spyOn, test } from "bun:test"
import { FakeJudgeClient, LocalObjectivesProvider, PROTOCOL, RelayCore, sha256Hex, type Sql, type SqlValue } from "@scp-dev/core"
import { HUB_LIMITS, type HubConn, type HubDeps, type HubGrant, type HubSocket, RelayHub } from "./hub"

const START = 1_800_000_000_000

class FakeSocket implements HubSocket {
  frames: any[] = []
  closeCode: number | undefined
  constructor(
    public conn: HubConn,
    private readonly live: Set<FakeSocket>,
  ) {}
  send(text: string): void {
    this.frames.push(JSON.parse(text))
  }
  close(code?: number): void {
    this.closeCode = code
    this.live.delete(this)
  }
  pushes(method: string): any[] {
    return this.frames.filter((f) => f.id === undefined && f.method === method).map((f) => f.params)
  }
}

function setup(
  limits: Partial<Record<keyof typeof HUB_LIMITS, number>> = {},
  objDirectory?: HubDeps["objDirectory"],
  transactional = true,
  features: Pick<HubDeps, "objectives" | "reviews"> = {},
  beforeEmit?: (frame: Record<string, unknown>) => void,
) {
  const db = new Database(":memory:")
  const sql: Sql = { all: <T>(q: string, ...p: SqlValue[]) => db.query(q).all(...p) as T[] }
  const live = new Set<FakeSocket>()
  const logs: Record<string, unknown>[] = []
  let scans = 0
  const frames: {
    frame: Record<string, unknown>
    sees: (m: { member: string; role: string | null }) => boolean
    render: Parameters<NonNullable<HubDeps["objDashboard"]>>[2]
  }[] = []
  const clock = { now: START }
  const deps: HubDeps = {
    sql,
    ...features,
    hash: (v) => new Bun.CryptoHasher("sha256").update(v).digest("hex"),
    ...(transactional ? { transaction: <T>(fn: () => T) => db.transaction(fn)() } : {}),
    now: () => clock.now,
    sockets: () => {
      scans++
      return [...live]
    },
    save: () => {},
    log: (event, fields) => logs.push({ event, ...fields }),
    limits: { ...HUB_LIMITS, machines: 16, endpoints: 512, sockets: 64, ...limits },
    ...(objDirectory ? { objDirectory } : {}),
    objDashboard: (frame, sees, render) => {
      beforeEmit?.(frame)
      frames.push({ frame, sees, render })
    },
  }
  const hub = new RelayHub(deps)
  hub.init({ user: "ada" })
  let id = 1
  const connect = (tokenId: string, actorId: string | null, extra: Partial<HubGrant> = {}) => {
    const s = new FakeSocket(
      RelayHub.connection({ tokenId, userId: "usr_1", actorId, expiresAt: clock.now + 3_600_000, scoped: false, role: null, ...extra }),
      live,
    )
    live.add(s)
    return s
  }
  const rpc = async (s: FakeSocket, method: string, params: unknown = {}) => {
    const n = id++
    await hub.message(s, JSON.stringify({ jsonrpc: "2.0", id: n, method, params }))
    return s.frames.find((f) => f.id === n)
  }
  const ok = async (s: FakeSocket, method: string, params: unknown = {}) => {
    const f = await rpc(s, method, params)
    if (f.error) throw new Error(`${method}: ${f.error.data?.code} ${f.error.message}`)
    return f.result
  }
  const bridge = async (machine: string, objectives: boolean, tokenId: string, actorId: string, chatSync = false) => {
    const s = connect(tokenId, actorId, chatSync ? { expiresAt: clock.now + 2 * 86_400_000 } : {})
    await ok(s, "hello", { protocol: PROTOCOL, machine, bridge: true, topics: true, objectives, ...(chatSync ? { chat_sync: true } : {}) })
    await ok(s, "mirror", {
      full: true,
      endpoints: [
        { address: "local/", kind: "human", presence: "online" },
        { address: "local/impl", kind: "agent", harness: "codex", presence: "online", parent_ep: null, depth: 0 },
      ],
    })
    await ok(s, "subscribe", { after: 0 })
    return s
  }
  const member = (id: string, role: "owner" | "admin" | "member" | null = "member", scoped = false) => ({ member: `mb_${id}`, name: id, role, scoped })
  const call = async (m: ReturnType<typeof member>, method: string, params: Record<string, unknown> = {}) => {
    const r = (await hub.objRpc(m, { jsonrpc: "2.0", id: 1, method, params })) as any
    if (r.error) throw Object.assign(new Error(r.error.message), { code: r.error.data?.code, reason: r.error.data?.reason })
    return r.result
  }
  const code = async (p: Promise<unknown>) => {
    try {
      await p
      return "ok"
    } catch (e) {
      return (e as { code?: string }).code
    }
  }
  return { hub, deps, ok, rpc, connect, bridge, member, call, code, frames, clock, db, sql, logs, scans: () => scans }
}

test("members are principals: an owner creates org spaces, a scoped session only reads, a non-member sees nothing of a private space", async () => {
  const { member, call, code, hub } = setup()
  const owner = member("ana", "owner")
  const s = await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  expect(s).toMatchObject({ address: "ada/scp", role: "admin" })
  const item = await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "hello" })
  expect(item).toMatchObject({ short_id: "SCP-1", address: "ada/scp/SCP-1", owner: "mb_ana" })
  expect(await code(call(member("ana", "owner", true), "obj_create", { space: "ada/scp", kind: "issue", title: "x" }))).toBe("unauthorized")
  expect(await code(call(member("bo"), "obj_get", { item: "SCP-1" }))).toBe("not_found")
  await call(owner, "obj_space_member", { space: "scp", principal: "member:bo", role: "member" })
  expect((await call(member("bo"), "obj_get", { item: "SCP-1" })).title).toBe("hello")
  const boot = (await hub.objBootstrap(member("bo"))) as any
  expect(boot).toMatchObject({ me: { id: "mb_bo", kind: "member" }, unread: 0, capabilities: expect.arrayContaining(["objectives", "objectives.chat"]) })
  expect(boot.spaces.map((x: any) => x.slug)).toEqual(["scp"])
})

test("a broker forwards its agent's calls, its machine's human acts as the member who bound it, and objectives messages reach only bridges that serve them", async () => {
  const { bridge, ok, member, call, frames } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const old = await bridge("desk", false, "tok_d", "bo")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  await call(owner, "obj_space_member", { space: "scp", principal: "ada/laptop/impl", role: "member" })
  await call(owner, "obj_space_member", { space: "scp", principal: "ada/desk/impl", role: "member" })
  const viaAgent = await ok(laptop, "obj_forward", {
    from: "impl",
    method: "obj_create",
    params: { space: "ada/scp", kind: "issue", title: "from the laptop" },
  })
  expect(viaAgent).toMatchObject({ short_id: "SCP-1", owner: null })
  const asHuman = await ok(laptop, "obj_forward", { from: "", method: "obj_create", params: { space: "ada/scp", kind: "issue", title: "by ana" } })
  expect(asHuman.owner).toBe("mb_ana")
  await call(owner, "obj_update", { item: "SCP-2", set: { agent: "ada/laptop/impl" } })
  await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "old one", agent: "ada/desk/impl" })
  expect(laptop.pushes("deliver").some((d) => d.message.obj?.item && d.message.via === "ada/#obj.scp.2")).toBe(true)
  expect(old.pushes("deliver").filter((d) => d.message.obj)).toEqual([])
  const created = frames.filter((f) => f.frame.type === "obj")
  expect(created.length).toBeGreaterThan(0)
  expect(created.at(-1)!.sees({ member: "mb_ana", role: "owner" })).toBe(true)
  expect(created.at(-1)!.sees({ member: "mb_zed", role: "member" })).toBe(false)
})

function publications(features: Pick<HubDeps, "reviews"> = {}) {
  const fixture = setup({}, undefined, true, features)
  const { hub, member, call, frames } = fixture
  const owner = member("ana", "owner")
  // biome-ignore-start lint/complexity/useLiteralKeys: replay private host callbacks and interrupt publication
  const core = hub["relay"]
  const host = core["objHost"]()
  // biome-ignore-end lint/complexity/useLiteralKeys: replay private host callbacks and interrupt publication
  const create = async (slug: string) => {
    await call(owner, "obj_space_create", { slug, key: slug.toUpperCase() })
    core.objCallAs({ principal: owner.member, kind: "member", steward: true }, "obj_create", { space: slug, kind: "issue", title: slug })
    frames.length = 0
    return core.takeObjOutbox().events[0]!
  }
  const chat = (chat: string, message: Record<string, unknown>) => host.chatMessage({ chat, owner: owner.member, space: "one", message })
  return { ...fixture, owner, core, host, create, chat }
}

test("a dashboard sees a committed event once per space and a turn once per chat", async () => {
  const { hub, frames, host, create, chat } = publications()
  const first = await create("one")
  const second = await create("two")
  expect(first.seq).toBe(second.seq)
  for (const event of [first, first, second]) {
    host.emit(event)
    hub.objFlush()
  }
  for (const name of ["left", "left", "right"]) chat(name, { seq: 1 })
  hub.objFlush()
  expect(frames.map(({ frame }) => frame.space ?? frame.chat)).toEqual([first.event.space, second.event.space, "left", "right"])
})

test("a callback offered without a dashboard can still reach one later", async () => {
  const { hub, frames, host, deps, create, chat } = publications()
  const event = await create("one")
  const dashboard = deps.objDashboard!
  const offer = () => {
    host.emit(event)
    chat("left", { seq: 1 })
    hub.objFlush()
  }
  delete deps.objDashboard
  offer()
  deps.objDashboard = () => false
  offer()
  deps.objDashboard = dashboard
  offer()
  expect(frames.map(({ frame }) => frame.type)).toEqual(["obj", "obj_chat"])
})

test("chat messages without a sequence each reach the dashboard", () => {
  const { hub, frames, chat } = publications()
  for (const text of ["first", "second"]) chat("left", { text })
  hub.objFlush()
  expect(frames.map(({ frame }) => frame.message)).toEqual([{ text: "first" }, { text: "second" }])
})

test("review recovery keeps dashboard retries and suppresses already published turns", () => {
  const { hub, deps, frames, chat, clock } = publications({ reviews: false })
  const dashboard = deps.objDashboard!
  chat("published", { seq: 1 })
  hub.objFlush()
  deps.objDashboard = () => {
    throw new Error("offline")
  }
  chat("retry", { seq: 1 })
  hub.objFlush()
  deps.objDashboard = dashboard
  chat("published", { seq: 1 })
  chat("queued", { seq: 1 })
  hub.enableReviews()
  clock.now += RelayCore.OBJ_RETRY_MS
  hub.objFlush()
  hub.objFlush()
  expect(frames.map(({ frame }) => frame.chat)).toEqual(["published", "retry", "queued"])
})

test("review recovery orders events independently in interleaved spaces", async () => {
  const { hub, frames, core, owner, create } = publications({ reviews: false })
  const one = await create("one")
  const two = await create("two")
  const write = (target: typeof core, space: string) =>
    target.objCallAs({ principal: owner.member, kind: "member", steward: true }, "obj_create", { space, kind: "issue", title: space })
  write(core, "one")
  hub.enableReviews()
  // biome-ignore lint/complexity/useLiteralKeys: queue both cores before flushing
  const live = hub["relay"]
  write(live, "one")
  write(live, "two")
  write(core, "one")
  write(core, "two")
  hub.objFlush()
  expect(frames.map(({ frame }) => [frame.space, frame.seq])).toEqual([
    [one.event.space, one.seq + 1],
    [one.event.space, one.seq + 2],
    [two.event.space, two.seq + 1],
    [one.event.space, one.seq + 3],
    [two.event.space, two.seq + 2],
  ])
})

test("review recovery orders turns per chat and keeps unsequenced messages in place", () => {
  const { hub, frames, chat, owner } = publications({ reviews: false })
  chat("left", { seq: 1 })
  hub.enableReviews()
  // biome-ignore lint/complexity/useLiteralKeys: queue turns on both sides of the core switch
  const live = hub["relay"]["objHost"]()
  live.chatMessage({ chat: "left", owner: owner.member, space: "one", message: { seq: 2 } })
  chat("right", { seq: 1 })
  chat("left", { text: "first" })
  chat("left", { seq: 3 })
  chat("left", { text: "second" })
  hub.objFlush()
  expect(frames.map(({ frame }) => [frame.chat, frame.message])).toEqual([
    ["left", { seq: 1 }],
    ["right", { seq: 1 }],
    ["left", { text: "first" }],
    ["left", { seq: 2 }],
    ["left", { text: "second" }],
    ["left", { seq: 3 }],
  ])
})

test("a dashboard failure retries only failed frames ahead of new callbacks", async () => {
  const { hub, frames, host, deps, create, chat, clock } = publications()
  const first = await create("one")
  const second = await create("two")
  const third = await create("three")
  const dashboard = deps.objDashboard!
  deps.objDashboard = (frame, sees, render) => {
    if (frame.space === second.event.space || frame.chat === "middle") throw new Error("offline")
    return dashboard(frame, sees, render)
  }
  host.emit(first)
  host.emit(second)
  for (const name of ["left", "middle", "right"]) chat(name, { text: name })
  hub.objFlush()
  expect(frames.map(({ frame }) => frame.space ?? frame.chat)).toEqual([first.event.space, "left", "right"])
  deps.objDashboard = dashboard
  clock.now += RelayCore.OBJ_RETRY_MS
  host.emit(third)
  chat("last", { text: "last" })
  hub.objFlush()
  hub.objFlush()
  expect(frames.map(({ frame }) => frame.space ?? frame.chat)).toEqual([
    first.event.space,
    "left",
    "right",
    second.event.space,
    "middle",
    third.event.space,
    "last",
  ])
})

test("the hub alarm retries a dashboard frame without another RPC", async () => {
  const { hub, deps, chat, frames, clock } = publications()
  await hub.alarm(async () => true)
  const dashboard = deps.objDashboard!
  deps.objDashboard = () => {
    throw new Error("offline")
  }
  chat("waiting", { seq: 1 })
  hub.objFlush()
  expect(hub.nextAlarm()).toBe(clock.now + RelayCore.OBJ_RETRY_MS)
  deps.objDashboard = dashboard
  clock.now += RelayCore.OBJ_RETRY_MS
  expect(await hub.alarm(async () => true)).toBeNull()
  expect(frames.map(({ frame }) => frame.chat)).toEqual(["waiting"])
})

test("one alarm retries a failed chat end and an unnumbered message exactly once", async () => {
  const { hub, host, deps, chat, frames, clock, bridge, logs } = publications()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const { objDashboard, sockets } = deps
  const offline = () => {
    throw new Error("offline")
  }
  deps.objDashboard = offline
  deps.sockets = offline
  chat("waiting", { text: "once" })
  host.endChat({ chat: "other", endpoint: "chat-other", machine: "laptop" })
  hub.objFlush()
  expect(logs.filter((line) => line.event === "relay_obj_flush_failed").map((line) => line.kind)).toEqual(["chat", "end"])
  deps.objDashboard = objDashboard!
  deps.sockets = sockets
  clock.now += RelayCore.OBJ_RETRY_MS
  expect(hub.nextAlarm()).toBe(clock.now)
  await hub.alarm(async () => true)
  hub.objFlush()
  expect(frames.map(({ frame }) => frame.message)).toEqual([{ text: "once" }])
  expect(laptop.pushes("obj_chat_end")).toEqual([{ chat: "other", endpoint: "chat-other" }])
  expect(hub.nextAlarm() ?? Infinity).toBeGreaterThan(clock.now + RelayCore.OBJ_RETRY_MS)
})

test("an unexpected outbox failure leaves the socket response intact", async () => {
  const { bridge, core, ok, chat, hub, frames, clock } = publications()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  chat("waiting", { seq: 1 })
  const take = core.takeObjOutbox
  core.takeObjOutbox = () => {
    core.takeObjOutbox = take
    throw new Error("outbox unavailable")
  }
  expect(await ok(laptop, "subscribe")).toHaveProperty("replayed")
  clock.now += RelayCore.OBJ_RETRY_MS
  expect(hub.nextAlarm()).toBe(clock.now)
  await hub.alarm(async () => true)
  expect(frames.map(({ frame }) => frame.chat)).toEqual(["waiting"])
})

async function chatPublications() {
  const fixture = publications()
  const { bridge, core, create, call, owner, hub, clock, logs } = fixture
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const event = await create("one")
  await call(owner, "obj_space_member", { space: "one", principal: "ada/laptop/impl", role: "member" })
  await call(owner, "obj_update", { item: "ONE-1", set: { agent: "ada/laptop/impl" } })
  const start = () => core.objCallAs({ principal: owner.member, kind: "member", steward: true }, "obj_chat_start", { item: "ONE-1" })
  const exhaust = async (kind: "start" | "chat") => {
    for (let attempt = 2; attempt <= 20; attempt++) {
      expect(logs.some((line) => line.dropped)).toBe(false)
      clock.now += RelayCore.OBJ_RETRY_MS
      expect(hub.nextAlarm()).toBe(clock.now)
      await hub.alarm(async () => true)
    }
    expect(logs.filter((line) => line.dropped)).toEqual([expect.objectContaining({ event: "relay_obj_flush_failed", kind, attempts: 20 })])
    expect(hub.nextAlarm() ?? Infinity).toBeGreaterThan(clock.now + RelayCore.OBJ_RETRY_MS)
  }
  return { ...fixture, laptop, event, start, exhaust }
}

test("a removed chat source cannot break later socket calls or block events and chats", async () => {
  const { laptop, ok, db, core, host, chat, frames, event, start, exhaust } = await chatPublications()
  start()
  const source = core.remoteEndpoint("laptop", "impl")
  db.query("DELETE FROM endpoints WHERE id = ?").run(source)
  // The machine lookup still succeeds, but whoami sees the removal.
  const machineOf = core.machineOf.bind(core)
  core.machineOf = (id) => (id === source ? "laptop" : machineOf(id))
  host.endChat({ chat: "other", endpoint: "chat-other", machine: "laptop" })
  chat("first", { seq: 1 })
  expect(await ok(laptop, "subscribe")).toHaveProperty("replayed")
  expect(laptop.pushes("obj_chat_end")).toEqual([{ chat: "other", endpoint: "chat-other" }])
  expect(frames.at(-1)?.frame.chat).toBe("first")
  frames.length = 0
  host.emit(event)
  chat("second", { seq: 1 })
  expect(await ok(laptop, "subscribe")).toHaveProperty("replayed")
  expect(frames.map(({ frame }) => frame.space ?? frame.chat)).toEqual([event.event.space, "second"])
  await exhaust("start")
  expect(laptop.pushes("obj_chat_end")).toHaveLength(1)
})

test("a dashboard that keeps failing loses the frame after 20 spaced attempts without delaying chat starts or stops", async () => {
  const { hub, laptop, ok, host, deps, chat, start, exhaust } = await chatPublications()
  let attempts = 0
  deps.objDashboard = (frame) => {
    if (frame.chat !== "stuck") return
    attempts++
    throw new Error("dashboard offline")
  }
  chat("stuck", { seq: 1 })
  start()
  host.endChat({ chat: "other", endpoint: "chat-other", machine: "laptop" })
  expect(await ok(laptop, "subscribe")).toHaveProperty("replayed")
  expect(laptop.pushes("obj_chat")).toHaveLength(1)
  expect(laptop.pushes("obj_chat_end")).toHaveLength(1)
  expect(attempts).toBe(1)
  chat("stuck", { seq: 1 })
  for (let i = 0; i < 25; i++) hub.objFlush()
  expect(attempts).toBe(1)
  await exhaust("chat")
  hub.objFlush()
  expect(attempts).toBe(20)
  expect(laptop.pushes("obj_chat")).toHaveLength(1)
  expect(laptop.pushes("obj_chat_end")).toHaveLength(1)
})

async function askFixture(verdict?: "hold" | "redact") {
  const { hub, bridge, member, call, ok, sql, frames, logs } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  await call(owner, "obj_space_member", { space: "scp", principal: "ada/laptop/impl", role: "member" })
  const item = await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "decide", agent: "ada/laptop/impl" })
  if (verdict) {
    const redactions = verdict === "redact" ? [{ quote: "A or B?", kind: "question" }] : []
    const judge = new FakeJudgeClient([JSON.stringify({ verdict, categories: ["private"], reason: "test", redactions })])
    hub.configureJudge(
      {
        mode: "enforce",
        fail: "open",
        timeout_s: 5,
        model: { id: "openrouter/test/judge", effort: "medium", key_env: "JUDGE_API_KEY" },
        budget: { per_minute: Infinity, per_hour: Infinity },
        boundaries: [{ from: "kind:human", to: "kind:agent" }],
      },
      { env: { JUDGE_API_KEY: "k" }, client: () => judge },
    )
  }
  const params = { item: item.id, text: "A or B?", client_id: "ask-1" }
  const ask = () => call(owner, "obj_ask", params)
  const forward = () => ok(laptop, "obj_forward", { from: "", method: "obj_ask", params })
  const requests = () => laptop.pushes("deliver").filter((d) => d.message.kind === "request")
  return { hub, sql, laptop, ok, ask, forward, requests, frames, logs }
}

test("a retried ask through the hub returns its first result and sends once", async () => {
  const { ask, laptop } = await askFixture()
  const first = await ask()
  const again = await ask()
  expect(first.message).toEqual(expect.any(String))
  expect(again).toEqual(first)
  expect(laptop.pushes("deliver").filter((d) => d.message.body?.text?.includes("A or B?")).length).toBe(1)
})

test("objectives alone keep the retention alarm running to expire asks", async () => {
  const { hub, member, call, clock, db } = setup()
  await call(member("ana", "owner"), "obj_space_create", { slug: "scp", key: "SCP" })
  db.run(`INSERT INTO obj_asks (message, item, comment, asker, target, created_at, expires_at)
          VALUES ('expired', 'item', 'comment', 'mb_ana', 'agent', 0, 1)`)
  expect(hub.nextAlarm()).toBe(clock.now + 86_400_000)
  clock.now += 86_400_000
  expect(await hub.alarm(async () => true)).toBe(clock.now + 86_400_000)
  expect(db.query("SELECT message FROM obj_asks").all()).toEqual([])
  expect(hub.purgeDue()).toBe(false)
})

for (const path of ["direct", "forwarded", "released", "legacy hold"] as const) {
  test(`an immediate reply answers the ask exactly once (${path})`, async () => {
    const held = path === "released" || path === "legacy hold"
    const { ask, forward, hub, laptop, ok, sql } = await askFixture(held ? "hold" : undefined)
    const replies: Promise<unknown>[] = []
    const send = laptop.send.bind(laptop)
    laptop.send = (text) => {
      send(text)
      const { method, params } = laptop.frames.at(-1)
      const message = params?.message
      if (method === "deliver" && message.kind === "request") {
        const reply = { to: message.from.address, kind: "reply", reply_to: message.id, body: "B" }
        queueMicrotask(() => replies.push(ok(laptop, "forward", { from: "impl", params: reply })))
      }
    }
    const result = await (path === "forwarded" ? forward() : ask())
    if (held) {
      expect(result.held).toBe(true)
      const id = hub.holds()[0]!.id
      sql.all("UPDATE obj_items SET agent = NULL, last_agent = NULL")
      if (path === "legacy hold") sql.all("UPDATE judge_holds SET origin = json_remove(origin, '$.obj.comment', '$.obj.to') WHERE id = ?", id)
      else sql.all("DELETE FROM obj_host_state WHERE key = ?", `hold:${id}`)
      await hub.holdRelease(id, { by: "ana" })
    }
    await Promise.all(replies)
    expect(replies).toHaveLength(1)
    expect(sql.all("SELECT body, reply_to FROM obj_comments WHERE kind = 'answer'")).toEqual([{ body: "B", reply_to: result.ask.id }])
    expect(sql.all("SELECT id FROM obj_events WHERE type = 'answered'")).toHaveLength(1)
    expect(sql.all("SELECT message FROM obj_asks")).toEqual([])
  })
}

function failOnce(sql: Sql, statement: string, event?: string) {
  const all = sql.all
  sql.all = (query, ...params) => {
    if (query.includes(statement) && (!event || params.includes(event))) {
      sql.all = all
      throw new Error("storage failure")
    }
    return all(query, ...params)
  }
}

for (const step of ["askSent", "objState"]) {
  test(`a held ask survives failed ${step} bookkeeping`, async () => {
    const { ask, hub, sql, logs } = await askFixture("hold")
    if (step === "askSent") failOnce(sql, "UPDATE obj_comments SET error = ?", "held")
    else failOnce(sql, "INSERT OR REPLACE INTO obj_host_state")
    const sent = await ask()
    expect(sent).toMatchObject({ held: true, message: null, pending: false })
    expect(await ask()).toEqual(sent)
    expect(hub.holds()).toHaveLength(1)
    const id = hub.holds()[0]!.id
    expect(logs).toContainEqual(
      expect.objectContaining({
        event: "relay_obj_bookkeeping_failed",
        step: step === "askSent" ? "hold marker" : "hold record",
        hold: id,
        comment: sent.ask.id,
      }),
    )
    const saved = sql.all<{ value: string }>("SELECT value FROM obj_host_state WHERE key = ?", `hold:${id}`)
    if (step === "askSent") expect(JSON.parse(saved[0]!.value)).toMatchObject({ comment: sent.ask.id })
    else {
      expect(saved).toEqual([])
      expect(sql.all("SELECT error FROM obj_comments WHERE id = ?", sent.ask.id)).toEqual([{ error: "held" }])
    }
  })
}

test("a held ask can be released and answered after the hold record write fails", async () => {
  const { ask, hub, sql, laptop, ok, requests } = await askFixture("hold")
  failOnce(sql, "INSERT OR REPLACE INTO obj_host_state")
  const sent = await ask()
  expect(sent.held).toBe(true)
  const id = hub.holds()[0]!.id
  expect(sql.all("SELECT value FROM obj_host_state WHERE key = ?", `hold:${id}`)).toEqual([])
  expect(requests()).toHaveLength(0)
  const released = await hub.holdRelease(id, { by: "ana" })
  expect(requests().map((d) => d.message.id)).toEqual([released.id])
  const { message } = requests()[0]
  const reply = { to: message.from.address, kind: "reply", reply_to: message.id, body: "B" }
  await ok(laptop, "forward", { from: "impl", params: reply })
  expect(sql.all("SELECT body, reply_to FROM obj_comments WHERE kind = 'answer'")).toEqual([{ body: "B", reply_to: sent.ask.id }])
})

for (const held of [false, true]) {
  test(`a failed ask registration rolls back the ${held ? "release" : "send"} and allows a retry`, async () => {
    const { ask, hub, sql, requests } = await askFixture(held ? "hold" : undefined)
    if (held) expect((await ask()).held).toBe(true)
    const id = held ? hub.holds()[0]!.id : null
    failOnce(sql, "INSERT OR IGNORE INTO obj_asks")
    if (id) await expect(hub.holdRelease(id, { by: "ana" })).rejects.toThrow()
    else expect(await ask()).toMatchObject({ message: null, pending: false, error: "unavailable" })
    expect(sql.all("SELECT id FROM messages WHERE kind = 'request'")).toEqual([])
    expect(requests()).toHaveLength(0)
    expect(sql.all("SELECT message FROM obj_asks")).toEqual([])
    if (id) expect(hub.holdShow(id).state).toBe("held")
    const message = id ? (await hub.holdRelease(id, { by: "ana" })).id : (await ask()).message
    expect(message).toBeString()
    expect(requests().map((d) => d.message.id)).toEqual([message])
    expect(sql.all("SELECT message FROM obj_asks")).toEqual([{ message }])
  })
}

for (const step of ["push", "judge audit", "dashboard"]) {
  test(`an ask keeps its committed message id on a ${step} failure and replays it on retry`, async () => {
    const { ask, sql, frames } = await askFixture(step === "judge audit" ? "redact" : undefined)
    if (step === "push") failOnce(sql, "SELECT m.*, d.seq AS seq, d.endpoint AS recipient")
    if (step === "judge audit") failOnce(sql, "INSERT INTO audit", "judge_redact")
    if (step === "dashboard")
      frames.push = () => {
        throw new Error("dashboard unavailable")
      }
    const result = await ask()
    expect(result.message).toBeString()
    expect(await ask()).toEqual(result)
    expect(sql.all("SELECT id FROM messages WHERE kind = 'request'")).toEqual([{ id: result.message }])
    expect(sql.all("SELECT message FROM obj_asks")).toEqual([{ message: result.message }])
  })
}

test("a failed release notice preserves the committed message and the original held result", async () => {
  const { ask, hub, sql, logs } = await askFixture("hold")
  const result = await ask()
  const id = hub.holds()[0]!.id
  hub.xnotice = () => {
    throw new Error("notice unavailable")
  }
  const released = await hub.holdRelease(id, { by: "ana" })
  expect(hub.holdShow(id).state).toBe("released")
  expect(logs).toContainEqual({ event: "relay_after_commit_error", account: "ada", method: "holdRelease", hold: id, error: "Error" })
  expect(await ask()).toEqual(result)
  expect(sql.all("SELECT message FROM obj_asks")).toEqual([{ message: released.id }])
})

test("an account that keeps objectives is never purged as idle", async () => {
  const { hub, member, call, clock } = setup()
  await hub.alarm(async () => true)
  clock.now += HUB_LIMITS.idlePurgeS * 1000
  await hub.alarm(async () => true)
  expect(hub.purgeDue()).toBe(true)
  await call(member("ana", "owner"), "obj_space_create", { slug: "scp", key: "SCP" })
  clock.now += HUB_LIMITS.idlePurgeS * 1000
  await hub.alarm(async () => true)
  expect(hub.purgeDue()).toBe(false)
})

test("a side chat starts from a bridged agent whose harness session its machine keeps, and not from one on a machine without objectives", async () => {
  const { bridge, member, call, code } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  await bridge("desk", false, "tok_d", "ana")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  for (const machine of ["laptop", "desk"]) await call(owner, "obj_space_member", { space: "scp", principal: `ada/${machine}/impl`, role: "member" })
  const item = await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "decide", agent: "ada/laptop/impl" })
  const chat = await call(owner, "obj_chat_start", { item: item.id })
  expect(laptop.pushes("obj_chat").map((p) => p.chat)).toEqual([chat.id])
  const other = await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "elsewhere", agent: "ada/desk/impl" })
  expect(await code(call(owner, "obj_chat_start", { item: other.id }))).toBe("invalid_params")
})

test("a hub chat that ends stops its launcher through the bridge of the agent's machine", async () => {
  const { bridge, member, call, db } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  await call(owner, "obj_space_member", { space: "scp", principal: "ada/laptop/impl", role: "member" })
  const item = await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "decide", agent: "ada/laptop/impl" })
  db.query("UPDATE endpoints SET harness_session = 's1' WHERE id = ?").run(item.agent)
  const chat = await call(owner, "obj_chat_start", { item: item.id })
  expect(laptop.pushes("obj_chat").map((p) => p.chat)).toEqual([chat.id])
  await call(owner, "obj_chat_end", { chat: chat.id })
  expect(laptop.pushes("obj_chat_end")).toEqual([{ chat: chat.id, endpoint: chat.endpoint }])
})

test("a side chat's turn goes out when someone else wrote on the chat's thread first", async () => {
  const { bridge, member, call, db, ok } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const desk = await bridge("desk", true, "tok_d", "bo")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  await call(owner, "obj_space_member", { space: "scp", principal: "ada/laptop/impl", role: "member" })
  const item = await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "decide", agent: "ada/laptop/impl" })
  db.query("UPDATE endpoints SET harness_session = 's1' WHERE id = ?").run(item.agent)
  const chat = await call(owner, "obj_chat_start", { item: item.id })
  const { token } = laptop.pushes("obj_chat").find((p) => p.chat === chat.id)
  await ok(laptop, "mirror", {
    endpoints: [{ address: `local/${chat.endpoint}`, kind: "agent", harness: "codex", presence: "online", parent_ep: null, depth: 0 }],
  })
  await ok(laptop, "obj_forward", { from: chat.endpoint, method: "obj_chat_state", params: { chat: chat.id, state: "ready", token } })
  await ok(desk, "forward", { from: "", params: { to: `ada/laptop/${chat.endpoint}`, body: "first", thread: `chat:${chat.id}` } })
  await call(owner, "obj_chat_send", { chat: chat.id, text: "a real turn" })
  const turns = laptop.pushes("deliver").filter((d) => d.message.thread === `chat:${chat.id}` && d.message.obj?.type === "chat")
  expect(turns.map((d) => d.message.body.text)).toEqual(["a real turn"])
})

test("a side chat turn reaches the chat's machine tagged with its chat, and an ordinary message on a chat's thread carries no tag, a client-set one included", async () => {
  const { bridge, member, call, db, ok } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const desk = await bridge("desk", true, "tok_d", "ana")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  await call(owner, "obj_space_member", { space: "scp", principal: "ada/laptop/impl", role: "member" })
  const item = await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "decide", agent: "ada/laptop/impl" })
  db.query("UPDATE endpoints SET harness_session = 's1' WHERE id = ?").run(item.agent)
  const ready = async () => {
    const chat = await call(owner, "obj_chat_start", { item: item.id })
    const { token } = laptop.pushes("obj_chat").find((p) => p.chat === chat.id)
    await ok(laptop, "mirror", {
      endpoints: [{ address: `local/${chat.endpoint}`, kind: "agent", harness: "codex", presence: "online", parent_ep: null, depth: 0 }],
    })
    await ok(laptop, "obj_forward", { from: chat.endpoint, method: "obj_chat_state", params: { chat: chat.id, state: "ready", token } })
    return chat
  }
  const delivered = (chat: { id: string }) => laptop.pushes("deliver").filter((d) => d.message.thread === `chat:${chat.id}`)
  const probed = await ready()
  const to = `ada/laptop/${probed.endpoint}`
  const thread = `chat:${probed.id}`
  await ok(desk, "forward", { from: "", params: { to, body: "untagged", thread } })
  await ok(desk, "forward", {
    from: "",
    params: { to, body: "forged", thread, obj: { space: "ada/scp", item: item.id, seq: 1, type: "chat", chat: probed.id } },
  })
  expect(delivered(probed).map((d) => [d.message.body.text, d.message.obj ?? null])).toEqual([
    ["untagged", null],
    ["forged", null],
  ])
  const chat = await ready()
  await call(owner, "obj_chat_send", { chat: chat.id, text: "a real turn" })
  expect(delivered(chat).map((d) => d.message)).toEqual([
    expect.objectContaining({
      body: expect.objectContaining({ text: "a real turn" }),
      obj: expect.objectContaining({ type: "chat", chat: chat.id, item: item.id }),
    }),
  ])
})

test("a retry of an ask whose first send is still being judged is told to wait, and then gets the final result", async () => {
  const { hub, bridge, member, call, code } = setup()
  const judge = new FakeJudgeClient([JSON.stringify({ verdict: "pass", categories: [], reason: "test", redactions: [] })], { delayMs: 400 })
  hub.configureJudge(
    {
      mode: "enforce",
      fail: "open",
      timeout_s: 5,
      model: { id: "openrouter/test/judge", effort: "medium", key_env: "JUDGE_API_KEY" },
      budget: { per_minute: Infinity, per_hour: Infinity },
      boundaries: [{ from: "*", to: "*" }],
    },
    { env: { JUDGE_API_KEY: "k" }, client: () => judge },
  )
  await bridge("laptop", true, "tok_l", "ana")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  await call(owner, "obj_space_member", { space: "scp", principal: "ada/laptop/impl", role: "member" })
  const item = await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "decide", agent: "ada/laptop/impl" })
  const ask = { item: item.id, text: "A or B?", client_id: "ask-1" }
  const first = call(owner, "obj_ask", ask)
  while (!judge.calls) await Bun.sleep(5)
  expect(await code(call(owner, "obj_ask", ask))).toBe("unavailable")
  const sent = await first
  expect(sent.message).toBeString()
  expect(await call(owner, "obj_ask", ask)).toEqual(sent)
})

test("a failed route lookup retries only the unfinished recipients of one delivery", async () => {
  const { hub, bridge, sql, member, call, ok, clock } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const desk = await bridge("desk", true, "tok_d", "bo")
  const tablet = await bridge("tablet", true, "tok_t", "cat")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  for (const machine of ["laptop", "desk", "tablet"]) await call(owner, "obj_space_member", { space: "scp", principal: `ada/${machine}/impl`, role: "member" })
  const item = await call(owner, "obj_create", { space: "scp", title: "work", kind: "issue" })
  for (const socket of [laptop, desk, tablet]) await ok(socket, "obj_forward", { from: "impl", method: "obj_subscribe", params: { item: item.id } })
  const all = sql.all
  let routes = 0
  sql.all = <T>(query: string, ...args: SqlValue[]) => {
    if (query.startsWith("SELECT m.*, d.seq AS seq, d.endpoint AS recipient") && ++routes === 2) throw new Error("lookup failed")
    return all<T>(query, ...args)
  }
  const messages = (socket: FakeSocket) => socket.pushes("deliver").filter((d) => d.message.obj?.item === item.id)
  await call(owner, "obj_update", { item: item.id, set: { state: "done" } })
  expect([laptop, desk, tablet].flatMap(messages)).toHaveLength(2)
  clock.now += RelayCore.OBJ_RETRY_MS
  hub.objFlush()
  hub.objFlush()
  expect(messages(laptop)).toHaveLength(1)
  expect(messages(desk)).toHaveLength(1)
  expect(messages(tablet)).toHaveLength(1)
  expect(messages(desk)[0].message.id).toBe(messages(laptop)[0].message.id)
  expect(messages(tablet)[0].message.id).toBe(messages(laptop)[0].message.id)
})

test("a failed dashboard callback retries the middle event and the rest in order", async () => {
  let middle: number | undefined
  const { hub, member, call, frames, db, clock } = setup({}, undefined, true, {}, (frame) => {
    if (frame.type === "obj" && frame.seq === middle) {
      middle = undefined
      throw new Error("dashboard failed")
    }
  })
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  frames.length = 0
  const { seq } = db.query("SELECT seq FROM obj_spaces WHERE slug = 'scp'").get() as { seq: number }
  middle = seq + 2
  const ops = ["one", "two", "three"].map((title) => ({ method: "obj_create", params: { space: "scp", kind: "issue", title } }))
  await call(owner, "obj_batch", { ops })
  const published = () => frames.filter(({ frame }) => frame.type === "obj").map(({ frame }) => frame.seq)
  expect(published()).toEqual([seq + 1])
  clock.now += RelayCore.OBJ_RETRY_MS
  hub.objFlush()
  hub.objFlush()
  expect(published()).toEqual([seq + 1, seq + 2, seq + 3])
})

test("a broken dashboard event leaves socket responses and hub maintenance intact", async () => {
  const { member, call, code, ok, rpc, connect, hub, clock, db, logs } = setup({}, undefined, true, {}, () => {
    throw new Error("broken dashboard")
  })
  const client = connect("tok_c", "ana")
  await ok(client, "hello", { protocol: PROTOCOL, machine: "ci", claim: { handle: "impl" } })
  const result = await code(call(member("ana", "owner"), "obj_space_create", { slug: "scp", key: "SCP" }))
  clock.now += RelayCore.OBJ_RETRY_MS
  expect(await rpc(client, "whoami")).toMatchObject({ result: { address: "ada/ci/impl" } })
  clock.now += RelayCore.OBJ_RETRY_MS
  expect(await rpc(client, "no_such_method")).toMatchObject({ error: { data: { code: "method_not_found" } } })
  expect(result).toBe("ok")
  clock.now += 600_000
  await hub.alarm(async () => true)
  expect(db.query("SELECT value FROM hub_state WHERE key = 'last_sweep'").get()).toEqual({ value: clock.now })
  expect(logs.filter((line) => line.event === "relay_obj_flush_failed").length).toBeGreaterThanOrEqual(4)
})

test("a failed dashboard inbox refresh does not fail a committed batch", async () => {
  const { member, call, logs } = setup({}, undefined, true, {}, (frame) => {
    if (frame.type === "obj_inbox") throw new Error("broken inbox")
  })
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  await call(owner, "obj_batch", { ops: [{ method: "obj_create", params: { space: "scp", kind: "issue", title: "work" } }] })
  expect((await call(owner, "obj_get", { item: "SCP-1" })).title).toBe("work")
  expect(logs.at(-1)).toMatchObject({ event: "relay_obj_dashboard_failed", type: "obj_inbox" })
})

test("requests do not postpone a pending hub retry and recovery clears it", async () => {
  let broken = true
  const { hub, member, call, clock, frames } = setup({}, undefined, true, {}, () => {
    if (broken) throw new Error("broken dashboard")
  })
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  const due = clock.now + 1000
  expect(hub.nextAlarm()).toBe(due)
  clock.now += 999
  await call(owner, "obj_create", { space: "scp", kind: "issue", title: "work" })
  expect(hub.nextAlarm()).toBe(due)
  broken = false
  clock.now = due
  await hub.alarm(async () => true)
  expect(frames.filter(({ frame }) => frame.type === "obj")).toHaveLength(2)
  expect(hub.nextAlarm() ?? Infinity).toBeGreaterThan(clock.now + 5000)
})

test("hub alarms count spaced failures without sockets and drop only the event that keeps failing", async () => {
  let first: unknown
  const { hub, member, call, clock, frames, logs } = setup({}, undefined, true, {}, (frame) => {
    if (frame.type !== "obj") return
    first ??= frame.seq
    if (frame.seq === first) throw new Error("broken event")
  })
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  await call(owner, "obj_create", { space: "scp", kind: "issue", title: "work" })
  const published = () => frames.filter(({ frame }) => frame.type === "obj")
  for (let i = 0; i < 20; i++) hub.objFlush()
  for (let attempt = 2; attempt <= 20; attempt++) {
    expect(published()).toHaveLength(0)
    clock.now += 1000
    expect(hub.nextAlarm()).toBe(clock.now)
    await hub.alarm(async () => true)
  }
  expect(logs.at(-1)).toMatchObject({ event: "relay_obj_flush_failed", attempts: 20, dropped: true })
  expect(published().map(({ frame }) => frame.seq)).toEqual([Number(first) + 1])
  expect(hub.nextAlarm() ?? Infinity).toBeGreaterThan(clock.now + 5000)
})

async function chatSetup(held: boolean) {
  const { hub, bridge, member, call, db, clock, sql, frames, deps, connect, ok } = setup()
  const judge = new FakeJudgeClient([JSON.stringify({ verdict: "hold", categories: ["private"], reason: "test", redactions: [] })])
  if (held)
    hub.configureJudge(
      {
        mode: "enforce",
        fail: "open",
        timeout_s: 5,
        model: { id: "openrouter/test/judge", effort: "medium", key_env: "JUDGE_API_KEY" },
        budget: { per_minute: Infinity, per_hour: Infinity },
        boundaries: [{ from: "*", to: "*" }],
      },
      { env: { JUDGE_API_KEY: "k" }, client: () => judge },
    )
  const link = await bridge("laptop", true, "tok_l", "ana")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  await call(owner, "obj_space_member", { space: "scp", principal: "ada/laptop/impl", role: "member" })
  const item = await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "decide", agent: "ada/laptop/impl" })
  db.query("UPDATE endpoints SET harness_session = 's1' WHERE id = ?").run(item.agent)
  const chat = await call(owner, "obj_chat_start", { item: item.id })
  db.query("UPDATE obj_chats SET state = 'ready', endpoint_id = ? WHERE id = ?").run(item.agent, chat.id)
  const send = () => call(owner, "obj_chat_send", { chat: chat.id, text: "a turn", client_id: "turn" })
  const turns = () => sql.all("SELECT seq, from_kind, text FROM obj_chat_messages WHERE chat = ? ORDER BY seq", chat.id)
  const deliveries = () =>
    link
      .pushes("deliver")
      .filter((d) => d.message.thread === `chat:${chat.id}`)
      .map((d) => d.message.id)
  const record = (id: string) => sql.all<{ value: string }>("SELECT value FROM obj_host_state WHERE key = ?", `hold:${id}`)[0]?.value
  return { hub, call, owner, db, clock, chat, item, sql, frames, deps, send, turns, deliveries, record, connect, ok }
}

for (const state of ["unsent", "pending"]) {
  const failure = state === "pending" ? "the link write and take-back fail" : "the link write fails"
  for (const decision of ["released", "refused", "expired"] as const) {
    const title =
      decision === "released"
        ? `after ${failure}, the hub delivers on release but the chat turn stays ${state}`
        : `after ${failure}, the chat turn stays ${state} when the hold is ${decision}`
    test(title, async () => {
      const { hub, owner, clock, db, sql, send, turns, deliveries, record } = await chatSetup(true)
      failOnce(sql, "INSERT OR REPLACE INTO obj_host_state")
      if (state === "pending") {
        db.exec("CREATE TRIGGER no_unsend BEFORE UPDATE ON obj_chat_messages WHEN NEW.from_kind = 'unsent' BEGIN SELECT RAISE(FAIL, 'unsend failed'); END")
      }
      await expect(send()).rejects.toMatchObject({ code: "unavailable", message: "internal error" })
      db.exec("DROP TRIGGER IF EXISTS no_unsend")
      const id = hub.holds()[0]!.id
      expect(hub.holdShow(id).state).toBe("held")
      expect(record(id)).toBeUndefined()
      const expected = [{ seq: 1, from_kind: state, text: state === "pending" ? "a turn" : "" }]
      expect(turns()).toEqual(expected)
      expect(deliveries()).toEqual([])
      if (decision === "released") {
        const released = await hub.holdRelease(id, { by: owner.member })
        expect(deliveries()).toEqual([released.id])
      } else if (decision === "refused") hub.holdRefuse(id, "declined", owner.member)
      else {
        clock.now += 8 * 86_400_000
        await hub.alarm(async () => true)
      }
      expect(hub.holdShow(id).state).toBe(decision)
      if (decision !== "released") expect(deliveries()).toEqual([])
      expect(turns()).toEqual(expected)
    })
  }
}

test("a failed chatSent marks a delivered turn unsent and a retry with the same client_id delivers again", async () => {
  const { sql, send, turns, deliveries } = await chatSetup(false)
  failOnce(sql, "UPDATE obj_chat_messages SET from_kind = 'human'")
  await expect(send()).rejects.toMatchObject({ code: "unavailable", message: "internal error" })
  const first = deliveries()
  expect(first).toHaveLength(1)
  const unsent = { seq: 1, from_kind: "unsent", text: "" }
  expect(turns()).toEqual([unsent])
  expect(sql.all("SELECT client_id FROM obj_idem WHERE client_id = 'turn'")).toEqual([])
  const retry = await send()
  expect(retry.seq).toBe(2)
  expect(retry.id).not.toBe(first[0])
  expect(deliveries()).toEqual([...first, retry.id])
  expect(turns()).toEqual([unsent, { seq: 2, from_kind: "human", text: "a turn" }])
})

for (const decision of ["released", "refused", "expired"] as const) {
  const release = decision === "released"
  const title = release
    ? "the hub marks a released turn sent before clearing its hold link"
    : `a ${decision} hold clears its link before chatUnsend fails and leaves the turn pending`
  test(title, async () => {
    const { hub, owner, clock, db, chat, send, turns, deliveries, record } = await chatSetup(true)
    const { id, seq } = await send()
    expect(JSON.parse(record(id)!)).toEqual({ chat: chat.id, seq })
    db.exec(`
      CREATE TRIGGER no_report BEFORE UPDATE ON obj_chat_messages
      WHEN NEW.from_kind = '${release ? "human" : "unsent"}' AND EXISTS (SELECT 1 FROM obj_host_state WHERE key LIKE 'hold:%' AND value = '')
      BEGIN SELECT RAISE(FAIL, 'storage failure'); END
    `)
    if (release) await expect(hub.holdRelease(id, { by: owner.member })).resolves.toMatchObject({ id: expect.any(String) })
    else if (decision === "refused") expect(() => hub.holdRefuse(id, "declined", owner.member)).toThrow("storage failure")
    else {
      clock.now += 8 * 86_400_000
      await expect(hub.alarm(async () => true)).rejects.toThrow("storage failure")
    }
    expect(hub.holdShow(id).state).toBe(decision)
    expect(deliveries()).toHaveLength(release ? 1 : 0)
    expect(record(id)).toBe("")
    expect(turns()).toEqual([{ seq, from_kind: release ? "human" : "pending", text: "a turn" }])
  })
}

for (const held of [false, true]) {
  test(`a ${held ? "released" : "direct"} chat turn cannot commit without its tag`, async () => {
    const { hub, call, owner, db, chat, item } = await chatSetup(held)
    const send = () => call(owner, "obj_chat_send", { chat: chat.id, text: "a turn" })
    let deliver = send
    if (held) {
      await send()
      const id = hub.holds()[0]!.id
      deliver = () => hub.holdRelease(id, { by: owner.member })
    }
    db.exec(`
      CREATE TRIGGER fail_insert BEFORE INSERT ON messages WHEN NEW.obj IS NOT NULL AND NEW.thread LIKE 'chat:%'
      BEGIN SELECT RAISE(ABORT, 'tag failed'); END;
      CREATE TRIGGER fail_update BEFORE UPDATE OF obj ON messages WHEN NEW.thread LIKE 'chat:%'
      BEGIN SELECT RAISE(ABORT, 'tag failed'); END;
    `)
    const turns = () => db.query("SELECT obj FROM messages WHERE thread = ?").all(`chat:${chat.id}`) as { obj: string }[]
    await expect(deliver()).rejects.toThrow()
    expect(turns()).toEqual([])
    db.exec("DROP TRIGGER fail_insert; DROP TRIGGER fail_update")
    await deliver()
    expect(turns().map((row) => JSON.parse(row.obj))).toEqual([expect.objectContaining({ type: "chat", chat: chat.id, item: item.id })])
  })
}

test("releasing a held chat turn after disabling the judge makes it visible once", async () => {
  const { hub, call, owner, chat } = await chatSetup(true)
  const sent = await call(owner, "obj_chat_send", { chat: chat.id, text: "internal numbers" })
  const messages = () => call(owner, "obj_chat_messages", { chat: chat.id })
  const id = hub.holds()[0]!.id
  hub.configureJudge(undefined)
  expect((await messages()).messages).toEqual([])
  await hub.holdRelease(id, { by: owner.member })
  await expect(hub.holdRelease(id, { by: owner.member })).rejects.toMatchObject({ code: "not_found" })
  expect((await messages()).messages).toMatchObject([{ seq: sent.seq, from: "human", text: "internal numbers" }])
})

test("a failed chatSent write retries the release without a second delivery", async () => {
  const { hub, call, owner, chat, sql, frames } = await chatSetup(true)
  const turn = await call(owner, "obj_chat_send", { chat: chat.id, text: "one turn" })
  const id = hub.holds()[0]!.id
  const all = sql.all
  failOnce(sql, "UPDATE obj_chat_messages SET from_kind = 'human'")
  const released = await hub.holdRelease(id, { by: owner.member })
  expect(sql.all).toBe(all)
  expect(hub.holdShow(id).state).toBe("released")
  expect(await call(owner, "obj_chat_messages", { chat: chat.id })).toMatchObject({
    messages: [{ seq: turn.seq, from: "human", text: "one turn" }],
    next: turn.seq,
  })
  expect(sql.all("SELECT value FROM obj_host_state WHERE key = ? AND value != ''", `hold:${id}`)).toEqual([])
  expect(sql.all("SELECT id FROM messages WHERE thread = ?", `chat:${chat.id}`)).toEqual([{ id: released.id }])
  expect(frames.filter(({ frame }) => frame.type === "obj_chat")).toHaveLength(1)
})

test("a failed chat link clear rolls back the release and its watcher notification", async () => {
  const { hub, call, owner, chat, sql, frames } = await chatSetup(true)
  await call(owner, "obj_chat_send", { chat: chat.id, text: "one turn" })
  const id = hub.holds()[0]!.id
  sql.all("CREATE TRIGGER keep_link BEFORE INSERT ON obj_host_state WHEN NEW.value = '' BEGIN SELECT RAISE(ABORT, 'link unavailable'); END")
  await expect(hub.holdRelease(id, { by: owner.member })).rejects.toThrow("link unavailable")
  hub.objFlush()
  expect(hub.holdShow(id).state).toBe("held")
  expect(sql.all("SELECT from_kind FROM obj_chat_messages WHERE chat = ?", chat.id)).toEqual([{ from_kind: "pending" }])
  expect(sql.all("SELECT value FROM obj_host_state WHERE key = ? AND value != ''", `hold:${id}`)).toHaveLength(1)
  expect(sql.all("SELECT id FROM messages WHERE thread = ?", `chat:${chat.id}`)).toEqual([])
  expect(frames.filter(({ frame }) => frame.type === "obj_chat")).toHaveLength(0)
  sql.all("DROP TRIGGER keep_link")
  await hub.holdRelease(id, { by: owner.member })
  expect(frames.filter(({ frame }) => frame.type === "obj_chat")).toHaveLength(1)
})

test("a held send to an unknown member follows the original machine binding across its first binding id", async () => {
  const { hub, connect, ok, db } = setup()
  const client = connect("grant", null)
  const { endpoint } = await ok(client, "hello", { protocol: PROTOCOL, machine: "desk", claim: { handle: "lead" } })
  // biome-ignore lint/complexity/useLiteralKeys: compare the stored recipient across binding changes
  const core = hub["relay"]
  const holder = () => core.objectiveHolder(endpoint.id)
  expect(holder().member).toBe("mb_0")
  db.run("UPDATE machines SET actor_id = '0', grant_binding = NULL WHERE name = 'desk'")
  const legacy = holder()
  expect(legacy.member).toBeNull()
  expect(core.checkObjectiveHolder(endpoint.address, legacy)).toBe(true)
  db.run("UPDATE machines SET grant_binding = 'first' WHERE name = 'desk'")
  expect(core.checkObjectiveHolder(endpoint.address, legacy)).toBe(true)
  const bound = holder()
  db.run("UPDATE machines SET token_id = 'other' WHERE name = 'desk'")
  expect(core.checkObjectiveHolder(endpoint.address, legacy)).toBe(false)
  expect(core.checkObjectiveHolder(endpoint.address, bound)).toBe(false)
  db.run("UPDATE machines SET token_id = 'grant', grant_binding = 'second' WHERE name = 'desk'")
  expect(core.checkObjectiveHolder(endpoint.address, bound)).toBe(false)
  db.run("UPDATE machines SET created_at = created_at + 1 WHERE name = 'desk'")
  expect(core.checkObjectiveHolder(endpoint.address, legacy)).toBe(false)
})

async function legacyChatHold() {
  const fixture = await heldObjective("chat")
  const { sql, id, chat } = fixture
  sql.all("UPDATE judge_holds SET origin = json_remove(origin, '$.objHolder', '$.obj.to') WHERE id = ?", id)
  sql.all("UPDATE obj_chats SET endpoint_id = NULL WHERE id = ?", chat.id)
  return fixture
}

test("a held chat turn without a holder record reaches the unchanged endpoint", async () => {
  const { release, sql, deliveries } = await legacyChatHold()
  const released = await release()
  expect(deliveries()).toEqual([released.id])
  expect(objectiveMailDrops(sql)).toEqual([])
})

test("a held bare handle stays reviewable on a read error and drops after a recorded holder change", async () => {
  const { hub, laptop, ok, sql, requests } = await askFixture("hold")
  const params = { to: "impl", kind: "request", thread: "obj:ordinary", body: "question" }
  const { held } = await ok(laptop, "forward", { from: "", params })
  const id = held.hold_id
  const release = () => hub.holdRelease(id, { by: "ana" })
  const endpoint = sql.all<{ id: string }>("SELECT id FROM endpoints WHERE remote = ?", "laptop/impl")[0]!.id
  const key = `obj_holder:${endpoint}`
  sql.all("INSERT OR REPLACE INTO hub_state (key, value) VALUES (?, ?)", key, START + 1)
  failOnce(sql, "SELECT value AS at FROM hub_state", key)
  await expect(release()).rejects.toMatchObject({ code: "unavailable", retryAfterS: 1 })
  expect(hub.holdShow(id).state).toBe("held")
  await expect(release()).rejects.toMatchObject({ code: "not_found", message: "message not delivered because the objectives recipient changed" })
  expect(hub.holdShow(id).state).toBe("refused")
  expect(requests()).toEqual([])
  expect(objectiveMailDrops(sql)).toEqual([{ endpoint, deliveries: 1, reason: "carry" }])
  const notices = laptop.pushes("deliver").filter((d) => d.message.body.text.includes(id))
  expect(notices).toMatchObject([{ endpoint: "laptop/", message: { body: { text: expect.stringContaining("objectives recipient changed") } } }])
})

test("a legacy chat hold drops once when another member claims the retired endpoint's address", async () => {
  const { hub, connect, ok, clock, item, chat, sql, id, release, notices, turns } = await legacyChatHold()
  const admin = connect("admin", "n", { role: "admin" })
  await ok(admin, "hello", { protocol: PROTOCOL, observe: true })
  await ok(admin, "machines_rm", { name: "laptop" })
  const claim = (handle: string) => ok(connect("next", "n"), "hello", { protocol: PROTOCOL, machine: "laptop", claim: { handle, exact: true } })
  // Only the replacement endpoint is newer than the hold.
  await claim("other")
  clock.now++
  const { endpoint } = await claim("impl")
  expect(endpoint.id).not.toBe(item.agent)
  expect(sql.all("SELECT value FROM hub_state WHERE key = ?", `obj_holder:${endpoint.id}`)).toEqual([])
  await expect(release()).rejects.toMatchObject({ code: "not_found", message: "message not delivered because the objectives recipient changed" })
  expect(hub.holdShow(id).state).toBe("refused")
  await expect(release()).rejects.toMatchObject({ code: "not_found" })
  expect(sql.all("SELECT id FROM messages WHERE thread = ?", `chat:${chat.id}`)).toEqual([])
  expect(turns()).toMatchObject([{ from_kind: "unsent", text: "" }])
  expect(notices()).toEqual([{ body: expect.stringContaining("was not delivered because the objectives recipient changed") }])
  expect(objectiveMailDrops(sql)).toEqual([{ endpoint: endpoint.id, deliveries: 1, reason: "carry" }])
})

for (const change of ["new binding", "revoked binding", "invalid endpoint time", "invalid holder time", "invalid hold time"]) {
  test(`a legacy chat hold drops on a later or invalid timestamp (${change})`, async () => {
    const { hub, clock, item, sql, id, release } = await legacyChatHold()
    clock.now++
    if (change === "new binding") sql.all("UPDATE machines SET created_at = ? WHERE name = 'laptop'", clock.now)
    if (change === "revoked binding") {
      hub.revoke({ tokenId: "tok_l" })
      sql.all("DELETE FROM hub_state WHERE key = ?", `obj_holder:${item.agent}`)
    }
    if (change === "invalid endpoint time") sql.all("UPDATE endpoints SET created_at = 'unknown' WHERE id = ?", item.agent)
    if (change === "invalid holder time") sql.all("INSERT OR REPLACE INTO hub_state (key, value) VALUES (?, 1.5)", `obj_holder:${item.agent}`)
    if (change === "invalid hold time") sql.all("UPDATE judge_holds SET created_at = 'unknown' WHERE id = ?", id)
    const prior = objectiveMailDrops(sql)
    await expect(release()).rejects.toMatchObject({ code: "not_found", message: "message not delivered because the objectives recipient changed" })
    expect(objectiveMailDrops(sql)).toEqual([...prior, { endpoint: item.agent, deliveries: 1, reason: "carry" }])
  })
}

for (const change of ["different member", "unknown member on a new binding"]) {
  test(`a held chat turn is taken back once (${change})`, async () => {
    const { hub, call, owner, db, sql, chat, item } = await chatSetup(true)
    const sent = await call(owner, "obj_chat_send", { chat: chat.id, text: "private turn" })
    const id = hub.holds()[0]!.id
    if (change === "different member") db.run("UPDATE machines SET actor_id = 'n' WHERE name = 'laptop'")
    else db.run("UPDATE machines SET actor_id = '0', grant_binding = 'next' WHERE name = 'laptop'")
    const release = () => hub.holdRelease(id, { by: owner.member })
    await expect(release()).rejects.toMatchObject({ code: "not_found" })
    expect(db.query("SELECT body FROM messages WHERE kind = 'status' AND body LIKE ?").all(`%held for review as ${id}%`)).toEqual([
      { body: expect.stringContaining("was not delivered because the objectives recipient changed") },
    ])
    expect(hub.holdShow(id).state).toBe("refused")
    await expect(release()).rejects.toMatchObject({ code: "not_found" })
    expect(db.query("SELECT id FROM messages WHERE thread = ?").all(`chat:${chat.id}`)).toEqual([])
    expect(db.query("SELECT from_kind FROM obj_chat_messages WHERE chat = ? AND seq = ?").get(chat.id, sent.seq)).toEqual({ from_kind: "unsent" })
    expect(objectiveMailDrops(sql)).toEqual([{ endpoint: item.agent, deliveries: 1, reason: "carry" }])
  })
}

async function heldObjective(kind: "chat" | "ask") {
  const fixture = await chatSetup(true)
  const { hub, send, owner, sql, call, item } = fixture
  if (kind === "ask") await call(owner, "obj_ask", { item: item.id, text: "question" })
  else await send()
  const id = hub.holds()[0]!.id
  const release = (review = hub) => review.holdRelease(id, { by: owner.member })
  const notices = () =>
    sql.all(
      `SELECT m.body FROM messages m JOIN deliveries d ON d.message_id = m.id
       WHERE m.kind = 'status' AND m.body LIKE ? AND d.endpoint = (SELECT from_ep FROM judge_holds WHERE id = ?)`,
      `%held for review as ${id}%`,
      id,
    )
  return { ...fixture, id, release, notices }
}

for (const shape of ["saved chat", "missing chat", "missing ask"] as const) {
  test(`an untagged legacy hold checks the recipient before delivery (${shape})`, async () => {
    for (const changed of [false, true]) {
      const ask = shape === "missing ask"
      const { hub, sql, id, release, notices, item, chat, record, turns, clock, connect, ok } = await heldObjective(ask ? "ask" : "chat")
      sql.all("UPDATE judge_holds SET origin = json_remove(origin, '$.objHolder', '$.obj') WHERE id = ?", id)
      if (shape === "saved chat") expect(JSON.parse(record(id)!)).toEqual({ chat: chat.id, seq: 1 })
      else sql.all("DELETE FROM obj_host_state WHERE key = ?", `hold:${id}`)
      const delivered = () =>
        sql.all(
          "SELECT m.id, d.endpoint FROM messages m JOIN deliveries d ON d.message_id = m.id WHERE m.thread = ? AND m.body LIKE ?",
          ask ? `obj:${item.id}` : `chat:${chat.id}`,
          ask ? "%: question" : "a turn",
        )
      clock.now++
      if (!changed) {
        const released = await release()
        await expect(release()).rejects.toMatchObject({ code: "not_found" })
        expect(delivered()).toEqual([{ id: released.id, endpoint: item.agent }])
        expect(objectiveMailDrops(sql)).toEqual([])
        if (shape === "saved chat") expect(turns()).toMatchObject([{ from_kind: "human", text: "a turn" }])
        continue
      }
      hub.revoke({ tokenId: "tok_l" })
      const admin = connect("admin", "n", { role: "admin" })
      await ok(admin, "hello", { protocol: PROTOCOL, observe: true })
      await ok(admin, "machines_rm", { name: "laptop" })
      const { endpoint } = await ok(connect("next", "n"), "hello", { protocol: PROTOCOL, machine: "laptop", claim: { handle: "impl", exact: true } })
      expect(endpoint.id).not.toBe(item.agent)
      const prior = objectiveMailDrops(sql)
      await expect(release()).rejects.toMatchObject({ code: "not_found", message: "message not delivered because the objectives recipient changed" })
      expect(hub.holdShow(id).state).toBe("refused")
      await expect(release()).rejects.toMatchObject({ code: "not_found" })
      expect(delivered()).toEqual([])
      expect(notices()).toEqual([{ body: expect.stringContaining("was not delivered because the objectives recipient changed") }])
      expect(objectiveMailDrops(sql)).toEqual([...prior, { endpoint: shape === "saved chat" ? item.agent : endpoint.id, deliveries: 1, reason: "carry" }])
      if (shape === "saved chat") expect(turns()).toMatchObject([{ from_kind: "unsent", text: "" }])
    }
  })
}

for (const read of ["record", "chat endpoint", "holder history"]) {
  test(`a legacy hold stays reviewable after a failed read (${read})`, async () => {
    const { hub, sql, id, release, deliveries, notices, item, chat } = await heldObjective("chat")
    sql.all("UPDATE judge_holds SET origin = json_remove(origin, '$.objHolder', '$.obj') WHERE id = ?", id)
    if (read === "record") failOnce(sql, "SELECT value FROM obj_host_state", `hold:${id}`)
    else if (read === "chat endpoint") failOnce(sql, "SELECT endpoint_id FROM obj_chats", chat.id)
    else failOnce(sql, "SELECT value AS at FROM hub_state", `obj_holder:${item.agent}`)
    await expect(release()).rejects.toMatchObject({ code: "unavailable", retryAfterS: 1 })
    expect(hub.holdShow(id).state).toBe("held")
    expect(deliveries()).toEqual([])
    expect(notices()).toEqual([])
    const released = await release()
    expect(deliveries()).toEqual([released.id])
  })
}

async function changedChatHolder() {
  const fixture = await heldObjective("chat")
  fixture.db.run("UPDATE machines SET actor_id = 'n' WHERE name = 'laptop'")
  return fixture
}

test("a failed carry drop rolls back its audit and leaves no releasing hold", async () => {
  const { hub, id, release, sql, notices, turns, item } = await changedChatHolder()
  failOnce(sql, "UPDATE judge_holds SET state = ?", "refused")
  await expect(release()).rejects.toThrow("storage failure")
  expect(hub.holdShow(id).state).toBe("held")
  expect(objectiveMailDrops(sql)).toEqual([])
  expect(notices()).toEqual([])
  expect(turns()).toMatchObject([{ from_kind: "pending" }])
  await expect(release()).rejects.toMatchObject({ code: "not_found", message: "message not delivered because the objectives recipient changed" })
  expect(hub.holdShow(id).state).toBe("refused")
  expect(hub.holds("releasing")).toEqual([])
  expect(objectiveMailDrops(sql)).toEqual([{ endpoint: item.agent, deliveries: 1, reason: "carry" }])
})

test("a carry drop queues exactly one sender notice after a failed notice write", async () => {
  const { release, sql, notices, turns, record, id } = await changedChatHolder()
  failOnce(sql, "INSERT INTO messages")
  await expect(release()).rejects.toThrow("storage failure")
  expect(notices()).toEqual([])
  await expect(release()).rejects.toMatchObject({ code: "not_found" })
  await expect(release()).rejects.toMatchObject({ code: "not_found" })
  expect(notices()).toEqual([{ body: expect.stringContaining("was not delivered because the objectives recipient changed") }])
  expect(turns()).toMatchObject([{ from_kind: "unsent", text: "" }])
  expect(record(id)).toBe("")
  expect(objectiveMailDrops(sql)).toHaveLength(1)
})

test("a carry drop whose commit reply was lost cannot deliver on retry after restart", async () => {
  const { release, sql, db, deps, chat, clock, owner, id, notices, deliveries, item } = await changedChatHolder()
  const all = sql.all
  const transaction = deps.transaction!
  // Lose the first acknowledgement that makes the drop durable, including an autocommit.
  const loseReply = <T>(result: T): T => {
    if (!db.inTransaction && db.query("SELECT 1 FROM audit WHERE event = 'objectives_mail_dropped'").get()) {
      sql.all = all
      deps.transaction = transaction
      throw new Error("commit reply lost")
    }
    return result
  }
  sql.all = <T>(query: string, ...params: SqlValue[]) => loseReply(all<T>(query, ...params))
  deps.transaction = (fn) => loseReply(transaction(fn))
  await expect(release()).rejects.toThrow("commit reply lost")
  clock.now += 25 * 3_600_000
  db.query("UPDATE machines SET actor_id = ? WHERE name = 'laptop'").run(owner.name)
  const restarted = new RelayHub(deps)
  restarted.init({ user: item.address.split("/")[0] })
  await expect(release(restarted)).rejects.toMatchObject({ code: "not_found" })
  expect(restarted.holdShow(id).state).toBe("refused")
  expect(sql.all("SELECT id FROM messages WHERE thread = ?", `chat:${chat.id}`)).toEqual([])
  expect(deliveries()).toEqual([])
  expect(notices()).toHaveLength(1)
  expect(objectiveMailDrops(sql)).toHaveLength(1)
})

test("a held chat turn whose hold expires unreviewed is taken back, as a refused one is", async () => {
  const { hub, call, owner, db, clock, chat } = await chatSetup(true)
  const sent = await call(owner, "obj_chat_send", { chat: chat.id, text: "internal numbers" })
  const kind = () => (db.query("SELECT from_kind FROM obj_chat_messages WHERE chat = ? AND seq = ?").get(chat.id, sent.seq) as any).from_kind
  const kept = () => (db.query("SELECT value FROM obj_host_state WHERE key LIKE 'hold:%'").all() as any[]).map((r) => r.value).filter(Boolean)
  const [hold] = hub.holds()
  expect(hold?.state).toBe("held")
  expect(kind()).toBe("pending")
  expect(kept()).toHaveLength(1)
  clock.now += 8 * 86_400_000
  await hub.alarm(async () => true)
  expect(hub.holds().map((h) => h.state)).toEqual(["expired"])
  expect(kind()).toBe("unsent")
  expect(kept()).toEqual([])
})

test("a member's inbox mark tells that member's dashboards the new unread count", async () => {
  const { member, call, frames } = setup()
  const ana = member("ana", "owner")
  await call(ana, "obj_space_create", { slug: "scp", key: "SCP" })
  await call(member("bo"), "obj_spaces")
  await call(ana, "obj_space_member", { space: "scp", principal: "member:bo", role: "member" })
  await call(member("bo"), "obj_create", { space: "ada/scp", kind: "issue", title: "for ana", owner: "mb_ana" })
  expect((await call(ana, "obj_inbox", {})).unread).toBe(1)
  const before = frames.length
  await call(ana, "obj_inbox_mark", { all: true, read: true })
  const inbox = frames.slice(before).filter((f) => f.frame.type === "obj_inbox")
  expect(inbox.map((f) => f.frame.unread)).toEqual([0])
  expect(inbox[0]!.sees({ member: "mb_ana", role: "owner" })).toBe(true)
  expect(inbox[0]!.sees({ member: "mb_bo", role: "member" })).toBe(false)
})

test("an inbox mark over a hub socket tells that member's dashboards too", async () => {
  const { member, call, frames, bridge, ok } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const ana = member("ana", "owner")
  await call(ana, "obj_space_create", { slug: "scp", key: "SCP" })
  await call(member("bo"), "obj_spaces")
  await call(ana, "obj_space_member", { space: "scp", principal: "member:bo", role: "member" })
  await call(member("bo"), "obj_create", { space: "ada/scp", kind: "issue", title: "for ana", owner: "mb_ana" })
  const before = frames.length
  await ok(laptop, "obj_forward", { from: "", method: "obj_inbox_mark", params: { all: true, read: true } })
  const inbox = frames.slice(before).filter((f) => f.frame.type === "obj_inbox")
  expect(inbox.map((f) => f.frame.unread)).toEqual([0])
  expect(inbox[0]!.sees({ member: "mb_ana", role: "owner" })).toBe(true)
})

test("a request that is not JSON-RPC 2.0 changes nothing, alone or in a batch", async () => {
  const { hub, member, call } = setup()
  const owner = member("ana", "owner")
  for (const body of [
    { jsonrpc: "1.0", id: 1, method: "obj_space_create", params: { slug: "one", key: "ONE" } },
    { id: 2, method: "obj_space_create", params: { slug: "two", key: "TWO" } },
    { jsonrpc: "2.0", id: { x: 1 }, method: "obj_space_create", params: { slug: "three", key: "THR" } },
  ]) {
    expect(((await hub.objRpc(owner, body)) as any).error.code).toBe(-32600)
    expect(((await hub.objRpc(owner, [body])) as any)[0].error.code).toBe(-32600)
  }
  expect((await call(owner, "obj_spaces")).spaces).toEqual([])
})

test("a machine's human acts with its member's current role: a member who rejoins with less loses steward rights, an admin has them at once", async () => {
  const { ok, rpc, connect, member, call, hub } = setup()
  await call(member("ana", "owner"), "obj_space_create", { slug: "priv", key: "PRIV" })
  const bind = async (machine: string, tokenId: string, actorId: string, role: "admin" | "member") => {
    const s = connect(tokenId, actorId, { role })
    await ok(s, "hello", { protocol: PROTOCOL, machine, bridge: true, topics: true, objectives: true })
    await ok(s, "mirror", { full: true, endpoints: [{ address: "local/", kind: "human", presence: "online" }] })
    return s
  }
  const slugs = async (s: FakeSocket) => (await ok(s, "obj_forward", { from: "", method: "obj_spaces", params: {} })).spaces.map((x: any) => x.slug)
  const admin = await bind("cy-box", "tok_c", "cy", "admin")
  expect(await slugs(admin)).toEqual(["priv"])
  const before = await bind("bo-box", "tok_b1", "bo", "admin")
  expect(await slugs(before)).toEqual(["priv"])
  hub.revoke({ actorId: "bo" })
  const after = await bind("bo-new", "tok_b2", "bo", "member")
  expect(await slugs(after)).toEqual([])
  const refused = await rpc(after, "obj_forward", { from: "", method: "obj_space_update", params: { space: "ada/priv", set: { name: "taken" } } })
  expect(refused.error?.data?.code).toBe("not_found")
})

test("a waiting ask ends unauthorized once its member's membership ends, and never returns the answer", async () => {
  const { hub, ok, bridge, member, call } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "priv", key: "PRIV" })
  await call(owner, "obj_space_member", { space: "priv", principal: "ada/laptop/impl", role: "member" })
  const item = await call(owner, "obj_create", { space: "ada/priv", kind: "issue", title: "secret", agent: "ada/laptop/impl" })
  const asking = hub.objRpc(member("bo", "admin"), {
    jsonrpc: "2.0",
    id: 1,
    method: "obj_ask",
    params: { item: item.id, text: "A or B?", wait_s: 3 },
  }) as Promise<any>
  const ask = await (async () => {
    for (;;) {
      const d = laptop.pushes("deliver").find((p) => p.message.body?.text?.includes("A or B?"))
      if (d) return d
      await Bun.sleep(10)
    }
  })()
  hub.revoke({ actorId: "bo" })
  await ok(laptop, "forward", { from: "impl", params: { to: ask.message.from.address, kind: "reply", reply_to: ask.message.id, body: "B" } })
  const answered = await asking
  expect(answered.error?.data?.code).toBe("unauthorized")
  expect(JSON.stringify(answered)).not.toContain('"B"')
})

test("a short wait ends at its deadline and does not return an answer that came after it", async () => {
  const { ok, bridge, member, call } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "priv", key: "PRIV" })
  await call(owner, "obj_space_member", { space: "priv", principal: "ada/laptop/impl", role: "member" })
  const item = await call(owner, "obj_create", { space: "ada/priv", kind: "issue", title: "decide", agent: "ada/laptop/impl" })
  const asking = call(owner, "obj_ask", { item: item.id, text: "A or B?", wait_s: 0.05 })
  const ask = await (async () => {
    for (;;) {
      const d = laptop.pushes("deliver").find((p) => p.message.body?.text?.includes("A or B?"))
      if (d) return d
      await Bun.sleep(10)
    }
  })()
  await Bun.sleep(100)
  await ok(laptop, "forward", { from: "impl", params: { to: ask.message.from.address, kind: "reply", reply_to: ask.message.id, body: "B" } })
  const answered = await asking
  expect(answered.pending).toBe(true)
  expect(answered.answer ?? null).toBeNull()
})

test("a machine's human named by address is the member who bound the machine, and a member's agents are those on its machines", async () => {
  const { bridge, ok, member, call } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  await bridge("desk", true, "tok_d", "bo")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP", access: "org_write" })
  await ok(laptop, "obj_forward", { from: "", method: "obj_spaces", params: {} })
  const item = await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "owned", owner: "ada/laptop/me" })
  expect(item.owner).toBe("mb_ana")
  await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "mine", agent: "ada/laptop/impl" })
  await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "bo's", agent: "ada/desk/impl" })
  const titles = async (m: ReturnType<typeof member>) => (await call(m, "obj_items", { space: "ada/scp", view: "my_agents" })).items.map((i: any) => i.title)
  expect(await titles(owner)).toEqual(["mine"])
  expect(await titles(member("bo"))).toEqual(["bo's"])
  const agent = await ok(laptop, "obj_forward", { from: "impl", method: "obj_items", params: { space: "ada/scp", view: "my_agents" } })
  expect(agent.items.map((i: any) => i.title)).toEqual(["mine"])
})

test("the hub's objectives limits are configured with its other limits, and hello reports what the engine enforces", async () => {
  const { ok, connect, member, call, code, hub } = setup({ objPageMax: 50 } as Partial<Record<keyof typeof HUB_LIMITS, number>>)
  const observer = connect("tok_o", "ana", { role: "owner" })
  const hello = await ok(observer, "hello", { protocol: PROTOCOL, observe: true })
  expect(hello.limits).toMatchObject({ objPageMax: 50, objBatchOps: 100 })
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  expect(await code(call(owner, "obj_items", { space: "ada/scp", limit: 60 }))).toBe("invalid_params")
  expect((await call(owner, "obj_items", { space: "ada/scp", limit: 50 })).items).toEqual([])
  expect(((await hub.objBootstrap(owner)) as { views: unknown[] }).views).toEqual([])
})

test("an ask over a socket waits past the HTTP limit, up to the WebSocket one", async () => {
  const { ok, bridge, member, call } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  await call(owner, "obj_space_member", { space: "scp", principal: "ada/laptop/impl", role: "member" })
  const item = await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "decide", agent: "ada/laptop/impl" })
  const asking = ok(laptop, "obj_forward", { from: "", method: "obj_ask", params: { item: item.id, text: "A or B?", wait_s: 40 } })
  const ask = await (async () => {
    for (;;) {
      const d = laptop.pushes("deliver").find((p) => p.message.body?.text?.includes("A or B?"))
      if (d) return d
      await Bun.sleep(10)
    }
  })()
  try {
    setSystemTime(new Date(Date.now() + 30_000))
    await Bun.sleep(400)
    await ok(laptop, "forward", { from: "impl", params: { to: ask.message.from.address, kind: "reply", reply_to: ask.message.id, body: "B" } })
    const answered = await asking
    expect(answered.pending).toBe(false)
    expect(answered.answer?.body).toBe("B")
  } finally {
    setSystemTime()
  }
})

test("a batch entry after a wait runs with the member's authority as it stands then", async () => {
  const { hub, bridge, member, call } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "priv", key: "PRIV" })
  await call(owner, "obj_space_member", { space: "priv", principal: "ada/laptop/impl", role: "member" })
  const item = await call(owner, "obj_create", { space: "ada/priv", kind: "issue", title: "secret", agent: "ada/laptop/impl" })
  const batch = hub.objRpc(member("bo", "admin"), [
    { jsonrpc: "2.0", id: 1, method: "obj_ask", params: { item: item.id, text: "A or B?", wait_s: 2 } },
    { jsonrpc: "2.0", id: 2, method: "obj_update", params: { item: item.id, set: { title: "taken" } } },
  ]) as Promise<any[]>
  for (;;) {
    if (laptop.pushes("deliver").some((p) => p.message.body?.text?.includes("A or B?"))) break
    await Bun.sleep(10)
  }
  hub.revoke({ actorId: "bo" })
  const [, update] = await batch
  expect(update.error?.data?.code).toBe("unauthorized")
  expect((await call(owner, "obj_get", { item: item.id })).title).toBe("secret")
})

test("a batch entry after a wait runs no further once the credential that signed it in is revoked, the member staying", async () => {
  const { hub, bridge, member, call } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "priv", key: "PRIV" })
  await call(owner, "obj_space_member", { space: "priv", principal: "ada/laptop/impl", role: "member" })
  const item = await call(owner, "obj_create", { space: "ada/priv", kind: "issue", title: "secret", agent: "ada/laptop/impl" })
  const batch = hub.objRpc({ ...member("bo", "admin"), credential: "dev_bo" }, [
    { jsonrpc: "2.0", id: 1, method: "obj_ask", params: { item: item.id, text: "A or B?", wait_s: 2 } },
    { jsonrpc: "2.0", id: 2, method: "obj_update", params: { item: item.id, set: { title: "taken" } } },
  ]) as Promise<any[]>
  for (;;) {
    if (laptop.pushes("deliver").some((p) => p.message.body?.text?.includes("A or B?"))) break
    await Bun.sleep(10)
  }
  hub.revoke({ tokenId: "dev_bo" })
  const [, update] = await batch
  expect(update.error?.data?.code).toBe("unauthorized")
  expect((await call(owner, "obj_get", { item: item.id })).title).toBe("secret")
  expect((await call(member("bo", "admin"), "obj_update", { item: item.id, set: { title: "again" } })).title).toBe("again")
})

test("a batch entry after a wait runs no further once the credential that signed it in expires", async () => {
  const { hub, bridge, member, call, clock } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "priv", key: "PRIV" })
  await call(owner, "obj_space_member", { space: "priv", principal: "ada/laptop/impl", role: "member" })
  const item = await call(owner, "obj_create", { space: "ada/priv", kind: "issue", title: "secret", agent: "ada/laptop/impl" })
  const batch = hub.objRpc({ ...member("bo", "admin"), credential: "ses_bo", expires: clock.now + 60_000 }, [
    { jsonrpc: "2.0", id: 1, method: "obj_ask", params: { item: item.id, text: "A or B?", wait_s: 1 } },
    { jsonrpc: "2.0", id: 2, method: "obj_update", params: { item: item.id, set: { title: "taken" } } },
  ]) as Promise<any[]>
  for (;;) {
    if (laptop.pushes("deliver").some((p) => p.message.body?.text?.includes("A or B?"))) break
    await Bun.sleep(10)
  }
  clock.now += 60_000
  const [, update] = await batch
  expect(update.error?.data?.code).toBe("unauthorized")
  expect((await call(owner, "obj_get", { item: item.id })).title).toBe("secret")
})

test("a call whose credential the hub was told ended before the call arrived runs nothing", async () => {
  const { hub, member, call } = setup()
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "priv", key: "PRIV" })
  const item = await call(owner, "obj_create", { space: "ada/priv", kind: "issue", title: "secret" })
  hub.revoke({ tokenId: "dev_ana" })
  const [update] = (await hub.objRpc({ ...owner, credential: "dev_ana" }, [
    { jsonrpc: "2.0", id: 1, method: "obj_update", params: { item: item.id, set: { title: "taken" } } },
  ])) as any[]
  expect(update.error?.data?.code).toBe("unauthorized")
  expect((await call(owner, "obj_get", { item: item.id })).title).toBe("secret")
})

test("a human endpoint named as an owner, by id or as the account human, is stored as its member", async () => {
  const { bridge, member, call, db } = setup()
  await bridge("laptop", true, "tok_l", "ana")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP", access: "org_write" })
  const humans = db.query("SELECT id FROM endpoints WHERE kind = 'human'").all() as { id: string }[]
  expect(humans.length).toBeGreaterThan(1)
  for (const input of [...humans.map((h) => h.id), "ada/"]) {
    const item = await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: input, owner: input })
    expect([input, item.owner]).toEqual([input, "mb_ana"])
  }
})

test("an agent linked under a tree member across machines inherits its role in a private space", async () => {
  const { bridge, ok, member, call } = setup()
  await bridge("laptop", true, "tok_l", "ana")
  const desk = await bridge("desk", true, "tok_d", "ana")
  await ok(desk, "mirror", {
    endpoints: [{ address: "local/sub", kind: "agent", harness: "codex", presence: "online", parent_ep: null, depth: 0, parent_addr: "laptop/impl" }],
  })
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "priv", key: "PRIV" })
  await call(owner, "obj_space_member", { space: "priv", principal: "ada/laptop/impl", role: "member", tree: true })
  const item = await call(owner, "obj_create", { space: "ada/priv", kind: "issue", title: "secret" })
  const got = await ok(desk, "obj_forward", { from: "sub", method: "obj_get", params: { item: item.id } })
  expect(got.title).toBe("secret")
})

function grantEffects(db: Database) {
  return db.query("SELECT (SELECT COUNT(*) FROM obj_events) AS events, (SELECT seq FROM sqlite_sequence WHERE name = 'deliveries') AS deliveries").get()
}

test("a hub without a transaction hook does not advertise grant mappings", async () => {
  const { connect, ok } = setup({}, undefined, false)
  const hello = await ok(connect("tok", "ana"), "hello", { protocol: PROTOCOL, machine: "desk", bridge: true, objectives: true })
  expect(hello.capabilities).toContain("objectives")
  expect(hello).not.toHaveProperty("grant_maps")
})

test("only the current bridge can map a grant, with the original holders on that machine", async () => {
  const { ok, rpc, connect, member, call, db, clock } = setup()
  const hello = { protocol: PROTOCOL, machine: "desk", bridge: true, objectives: true }
  const link = connect("tok", "ana", { scoped: true })
  const { grant_maps: maps } = await ok(link, "hello", hello)
  expect(maps).toEqual({ version: 1, binding: expect.stringMatching(/^b_[0-9a-f]{32}$/) })
  const owner = member("ana", "owner")
  const method = "bridge_grant_map"
  const p = {
    binding: maps.binding,
    op_id: `g_${clock.now}_${"a".repeat(32)}`,
    from: "lead",
    from_holder: "old",
    child: "worker",
    child_holder: "first",
    objective: { item: "ada/scp/SCP-1" },
    title: "work",
  }
  const agent = (handle: string, incarnation: string, parent: string | null = null) => ({
    address: `local/${handle}`,
    kind: "agent",
    harness: "codex",
    presence: "online",
    incarnation,
    parent_ep: parent,
    depth: parent ? 1 : 0,
    tree: parent ?? handle,
  })
  const child = agent("worker", "first.0", "lead")
  await ok(link, "mirror", { endpoints: [{ address: "local/", kind: "human", presence: "online" }, agent("lead", "old.0")], full: true })
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  await call(owner, "obj_space_member", { space: "scp", principal: "ada/desk/lead", role: "member", tree: true })
  const item = await call(owner, "obj_create", { space: "scp", kind: "issue", title: "work", agent: "ada/desk/lead" })
  const before = grantEffects(db)
  expect((await rpc(link, method, p)).error.data).toMatchObject({ code: "unavailable", retry_after: expect.any(Number) })
  await ok(link, "mirror", { endpoints: [child] })
  for (const wrong of [
    { title: undefined },
    { steward: true },
    { child_holder: undefined },
    { granter_item: item.id },
    { objective: { item: "local/scp/SCP-1" } },
    { objective: { item: "else/scp/SCP-1" } },
  ])
    expect((await rpc(link, method, { ...p, ...wrong })).error.data.code).toBe("invalid_params")
  for (const wrong of [{ binding: `b_${"1".repeat(32)}` }, { child_holder: "later" }, { from: "", from_holder: undefined }])
    expect((await rpc(link, method, { ...p, ...wrong })).error.data.code).toBe("unauthorized")
  expect((await rpc(link, "obj_forward", { from: "lead", method, params: p })).error.data.code).toBe("invalid_params")
  expect(db.query("SELECT * FROM obj_grant_receipts").all()).toHaveLength(0)
  expect(grantEffects(db)).toEqual(before)
  const answer = await ok(link, method, { ...p, objective: { item: `  ${p.objective.item}  ` } })
  let after = grantEffects(db)
  expect(await ok(link, method, p)).toEqual(answer)
  expect(typeof answer.endpoint).toBe("string")
  expect(answer.mapping.item).toBe(item.id)
  expect((await call(owner, "obj_get", { item: item.id })).agent).toBe(answer.endpoint)
  const again = connect("tok", "ana", { scoped: true })
  expect((await ok(again, "hello", hello)).grant_maps).toEqual(maps)
  await ok(again, "mirror", { endpoints: [{ ...agent("renamed", "first.2", "lead"), was: "worker" }] })
  expect(await ok(again, method, { ...p, child: "renamed" })).toEqual(answer)
  expect(grantEffects(db)).toEqual(after)
  await call(owner, "obj_space_member", { space: "scp", principal: "ada/desk/lead", role: "guest", tree: true })
  after = grantEffects(db)
  const denied = { ...p, op_id: `g_${clock.now}_${"b".repeat(32)}`, child: "renamed", objective: { ...p.objective, kind: "issue" } }
  expect(await ok(again, method, denied)).toEqual({ mapping: null })
  expect(grantEffects(db)).toEqual(after)
  await ok(again, "mirror", { endpoints: [agent("renamed", "second.0", "lead")] })
  expect((await rpc(again, method, { ...p, child: "renamed" })).error.data.code).toBe("unauthorized")
  const rebound = connect("tok", "bo")
  expect((await ok(rebound, "hello", hello)).grant_maps.binding).not.toBe(maps.binding)
  expect((await rpc(rebound, method, p)).error.data.code).toBe("unauthorized")
  expect(db.query("SELECT * FROM obj_grant_receipts").all()).toHaveLength(2)
  expect(grantEffects(db)).toEqual(after)
})

test("grant mappings require a current member, a mirrored child with a role and fleet enabled", async () => {
  const members: { id: string; name: string; role: "owner" | "member" }[] = [{ id: "ana", name: "ana", role: "owner" }]
  const { hub, ok, rpc, connect, member, call, db, clock } = setup({}, () => members)
  const desk = { protocol: PROTOCOL, machine: "desk" }
  const direct = connect("tok", "ana")
  expect((await ok(direct, "hello", { ...desk, claim: { handle: "cli", harness: "codex" } })).grant_maps).toBeUndefined()
  const link = connect("tok", "ana", { role: "owner" })
  const hello = { ...desk, bridge: true, objectives: true }
  const { grant_maps: maps } = await ok(link, "hello", hello)
  const mirrors = [
    { address: "local/", kind: "human", presence: "online" },
    { address: "local/worker", kind: "agent", harness: "codex", presence: "online", parent_ep: null, depth: 0, incarnation: "holder.0" },
  ]
  await ok(link, "mirror", { full: true, endpoints: mirrors })
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "priv", key: "P" })
  const item = await call(owner, "obj_create", { space: "priv", kind: "issue", title: "work" })
  const method = "bridge_grant_map"
  const p = {
    binding: maps.binding,
    op_id: `g_${clock.now}_${"a".repeat(32)}`,
    from: "",
    child: "worker",
    child_holder: "holder",
    objective: { item: item.id },
    title: "work",
  }
  let before = grantEffects(db)
  expect((await rpc(link, method, { ...p, child: "cli" })).error.data.code).toBe("unauthorized")
  expect((await rpc(direct, method, p)).error.data.code).toBe("method_not_found")
  expect(((await hub.objRpc(owner, { jsonrpc: "2.0", method, params: p, id: 1 })) as any).error.data.code).toBe("method_not_found")
  expect((await rpc(link, "obj_forward", { from: "", method: "obj_batch", params: { ops: [{ method, params: p }] } })).error.data.code).toBe("invalid_params")
  expect(await ok(link, method, p)).toEqual({ mapping: null })
  expect(grantEffects(db)).toEqual(before)
  await call(owner, "obj_space_member", { space: "priv", principal: "ada/desk/worker", role: "member" })
  before = grantEffects(db)
  expect(await ok(link, method, p)).toEqual({ mapping: null })
  expect(grantEffects(db)).toEqual(before)
  const enable = (fleet: boolean) => call(owner, "obj_space_update", { space: "priv", set: { settings: { fleet } } })
  await enable(false)
  before = grantEffects(db)
  const next = () => ({ ...p, op_id: `g_${++clock.now}_${"b".repeat(32)}` })
  expect(await ok(link, method, next())).toEqual({ mapping: null })
  expect(grantEffects(db)).toEqual(before)
  await enable(true)
  expect((await call(owner, "obj_get", { item: item.id })).agent).toBeNull()
  before = grantEffects(db)
  const current = next()
  const ana = members.pop()!
  expect((await rpc(link, method, current)).error.data.code).toBe("unauthorized")
  expect(grantEffects(db)).toEqual(before)
  members.push(ana)
  const answer = await ok(link, method, current)
  expect(answer.mapping.item).toBe(item.id)
  before = grantEffects(db)
  members.length = 0
  expect((await rpc(link, method, current)).error.data.code).toBe("unauthorized")
  expect(grantEffects(db)).toEqual(before)
  members.push(ana)
  hub.revoke({ tokenId: "tok" })
  const now = connect("new", "ana", { role: "owner" })
  expect((await ok(now, "hello", hello)).grant_maps.binding).not.toBe(maps.binding)
  before = grantEffects(db)
  expect((await rpc(now, method, current)).error.data.code).toBe("unauthorized")
  expect(grantEffects(db)).toEqual(before)
})

const syncMethod = "obj_chat_sync"
const probe = { chat: "chat_abcdef", endpoint: "chat-abcdef" }
const syncHello = { protocol: PROTOCOL, machine: "laptop", bridge: true, objectives: true, chat_sync: true }

test("only an objectives bridge offering chat_sync to a chat hub negotiates it, once per link", async () => {
  for (const serves of [true, false]) {
    const { connect, ok, rpc } = setup({}, undefined, true, { objectives: serves })
    for (const offer of [syncHello, { ...syncHello, chat_sync: false }, { ...syncHello, objectives: false }, { ...syncHello, observe: true, bridge: false }]) {
      const link = connect("tok", "ana")
      const hello = await ok(link, "hello", offer)
      if (serves && offer === syncHello) {
        expect(hello.chat_sync).toBe(true)
        expect(await ok(link, syncMethod, { chats: [probe] })).toEqual({ states: ["unknown"] })
      } else {
        expect(hello).not.toHaveProperty("chat_sync")
        expect((await rpc(link, syncMethod, { chats: [probe] })).error.data.code).toBe("method_not_found")
      }
    }
  }
})

test("chat sync is absent from clients, HTTP, dashboard, providers, forwarding and batches", async () => {
  const { hub, connect, ok, rpc, bridge, call, member, code, sql } = setup()
  const link = await bridge("laptop", true, "tok", "ana", true)
  const client = connect("desk", "ana")
  const hello = { protocol: PROTOCOL, machine: "desk", human: true, tty: true }
  await ok(client, "hello", hello)
  const params = { chats: [probe] }
  const op = { method: syncMethod, params }
  const owner = member("ana", "owner")
  const refused = "method_not_found"
  expect((await rpc(client, syncMethod, params)).error.data.code).toBe(refused)
  expect(await code(call(owner, syncMethod, params))).toBe(refused)
  expect(
    await hub.batch(client.conn.grant, [
      { id: 1, method: "hello", params: hello },
      { id: 2, ...op },
    ]),
  ).toMatchObject([{ id: 1 }, { id: 2, error: { data: { code: refused } } }])
  const provider = new LocalObjectivesProvider(new RelayCore(sql, { hash: sha256Hex }).objectives)
  expect(await code(provider.call({ principal: owner.member, kind: "member", name: owner.name, steward: true, read_only: false }, syncMethod, params))).toBe(
    refused,
  )
  expect((await rpc(link, "obj_forward", { from: "", ...op })).error.data.code).toBe(refused)
  expect(await code(call(owner, "obj_batch", { ops: [op] }))).toBe(refused)
  expect((await rpc(link, "obj_forward", { from: "", method: "obj_batch", params: { ops: [op] } })).error.data.code).toBe(refused)
})

test("chat sync validates the bounded list and derives the account and machine from the connection", async () => {
  const { bridge, rpc, ok } = setup()
  const link = await bridge("laptop", true, "tok", "ana", true)
  for (const chats of [
    undefined,
    null,
    {},
    [],
    [null],
    [1],
    [{}],
    [{ ...probe, chat: 1 }],
    [{ ...probe, endpoint: false }],
    [{ ...probe, chat: "abcdef" }],
    [{ ...probe, endpoint: "other/chat-abcdef" }],
    [probe, { ...probe, endpoint: "chat-123456" }],
  ]) {
    expect((await rpc(link, syncMethod, { chats })).error.data.code).toBe("invalid_params")
  }
  for (const extra of [{ machine: "laptop" }, { account: "ada" }]) {
    expect((await rpc(link, syncMethod, { chats: [probe], ...extra })).error.data.code).toBe("invalid_params")
    expect((await rpc(link, syncMethod, { chats: [{ ...probe, ...extra }] })).error.data.code).toBe("invalid_params")
  }
  const chats = Array.from({ length: 64 }, (_, i) => ({ ...probe, chat: `chat_abcdef${i}` }))
  expect(await ok(link, syncMethod, { chats })).toEqual({ states: Array(64).fill("unknown") })
  expect((await rpc(link, syncMethod, { chats: [...chats, probe] })).error.data.code).toBe("too_large")
})

async function chatFixture({ sync = true, reviews = true, directory }: { sync?: boolean; reviews?: boolean; directory?: HubDeps["objDirectory"] } = {}) {
  const f = setup({}, directory, true, { reviews })
  const link = await f.bridge("laptop", true, "tok", "ana", sync)
  const owner = f.member("ana", "owner")
  await f.call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  await f.call(owner, "obj_space_member", { space: "scp", principal: "ada/laptop/impl", role: "member" })
  const item = await f.call(owner, "obj_create", { space: "scp", kind: "issue", title: "work", agent: "ada/laptop/impl" })
  const start = async () => {
    const { id, endpoint } = await f.call(owner, "obj_chat_start", { item: item.id })
    return { chat: id as string, endpoint: endpoint as string }
  }
  const ready = async (entry: typeof probe) => {
    const { token } = link.pushes("obj_chat").find((p) => p.chat === entry.chat)
    await f.ok(link, "mirror", {
      endpoints: [{ address: `local/${entry.endpoint}`, kind: "agent", harness: "codex", presence: "online", parent_ep: null, depth: 0 }],
    })
    await f.ok(link, "obj_forward", { from: entry.endpoint, method: "obj_chat_state", params: { chat: entry.chat, state: "ready", token } })
  }
  const end = (entry: typeof probe) => f.call(owner, "obj_chat_end", { chat: entry.chat })
  const states = async (socket: FakeSocket, ...chats: (typeof probe)[]) => (await f.ok(socket, syncMethod, { chats })).states
  return { ...f, link, owner, item, start, ready, end, states }
}

function failNextChatBindingLookup(sql: Sql) {
  const all = sql.all
  sql.all = <T>(query: string, ...args: SqlValue[]) => {
    if (query.startsWith("SELECT m.grant_binding, p.binding")) {
      sql.all = all
      throw new Error("chat binding lookup failed")
    }
    return all<T>(query, ...args)
  }
}

test("the alarm retries a chat end after a failed binding lookup and stops the launcher once", async () => {
  const { hub, link, sql, clock, start, end } = await chatFixture()
  const entry = await start()
  failNextChatBindingLookup(sql)
  await end(entry)
  expect(link.pushes("obj_chat_end")).toEqual([])
  clock.now += RelayCore.OBJ_RETRY_MS
  expect(hub.nextAlarm()).toBe(clock.now)
  await hub.alarm(async () => true)
  expect(link.pushes("obj_chat_end")).toEqual([entry])
  clock.now += RelayCore.OBJ_RETRY_MS
  await hub.alarm(async () => true)
  expect(link.pushes("obj_chat_end")).toEqual([entry])
})

test("the alarm retries a chat start after a failed binding lookup without failing the chat", async () => {
  const { hub, link, sql, db, clock, start, ready } = await chatFixture()
  failNextChatBindingLookup(sql)
  const entry = await start()
  expect(link.pushes("obj_chat")).toEqual([])
  expect(db.query("SELECT state FROM obj_chats WHERE id = ?").get(entry.chat)).toEqual({ state: "starting" })
  clock.now += RelayCore.OBJ_RETRY_MS
  expect(hub.nextAlarm()).toBe(clock.now)
  await hub.alarm(async () => true)
  expect(link.pushes("obj_chat").map((p) => p.chat)).toEqual([entry.chat])
  await ready(entry)
})

test("a retried live notification survives turning review on exactly once", async () => {
  const { hub, link, sql, clock, start, end, logs, owner } = await chatFixture({ reviews: false })
  const entry = await start()
  failNextChatBindingLookup(sql)
  await end(entry)
  const attempts = () => logs.filter((line) => line.event === "relay_obj_flush_failed" && line.kind === "end").map((line) => line.attempts)
  expect(attempts()).toEqual([1])
  const due = clock.now + RelayCore.OBJ_RETRY_MS
  expect(hub.nextAlarm()).toBe(due)
  clock.now = due - 1
  hub.enableReviews()
  expect((await hub.objBootstrap(owner)).capabilities).toContain("objectives.reviews")
  hub.objFlush()
  expect(link.pushes("obj_chat_end")).toEqual([])
  expect(hub.nextAlarm()).toBe(due)
  failNextChatBindingLookup(sql)
  clock.now = due
  await hub.alarm(async () => true)
  expect(attempts()).toEqual([1, 2])
  clock.now += RelayCore.OBJ_RETRY_MS
  await hub.alarm(async () => true)
  expect(link.pushes("obj_chat_end")).toEqual([entry])
  clock.now += RelayCore.OBJ_RETRY_MS
  await hub.alarm(async () => true)
  hub.objFlush()
  expect(link.pushes("obj_chat_end")).toEqual([entry])
})

async function pendingAssignment() {
  const { hub, link, frames, deps, clock, logs, owner } = await chatFixture({ reviews: false })
  frames.length = 0
  link.frames.length = 0
  // biome-ignore lint/complexity/useLiteralKeys: keep a writer on each core across the switch
  const current = () => hub["relay"]
  const prior = current()
  const create = (core: RelayCore, title: string) => {
    const caller = { principal: owner.member, kind: "member" as const, steward: true }
    const params = { space: "scp", kind: "issue", title, agent: "ada/laptop/impl" }
    return (core.objCallAs(caller, "obj_create", params) as { id: string }).id
  }
  const failNext = () => {
    const core = current()
    const delivery = core.delivery
    core.delivery = () => {
      core.delivery = delivery
      throw new Error("lookup failed")
    }
    const dashboard = deps.objDashboard!
    deps.objDashboard = () => {
      deps.objDashboard = dashboard
      throw new Error("dashboard failed")
    }
  }
  const attempts = (kind: string) => logs.filter((line) => line.event === "relay_obj_flush_failed" && line.kind === kind).map((line) => line.attempts)
  const received = (...ids: string[]) => {
    expect(link.pushes("deliver").map((d) => d.message.obj.item)).toEqual(ids)
    const events = frames.map(({ frame }) => frame.event as { item: string; type: string })
    expect(events.map((e) => [e.item, e.type])).toEqual(
      ids.flatMap((id) => [
        [id, "created"],
        [id, "assigned"],
      ]),
    )
  }
  const first = create(prior, "first")
  failNext()
  hub.objFlush()
  expect(attempts("delivery")).toEqual([1])
  expect(attempts("event")).toEqual([1])
  received()
  const due = clock.now + RelayCore.OBJ_RETRY_MS
  expect(hub.nextAlarm()).toBe(due)
  return { hub, clock, due, first, prior, current, create, failNext, attempts, received }
}

test("turning review on preserves the retry deadline and attempts for a failed delivery and dashboard event", async () => {
  const { hub, clock, due, first, failNext, attempts, received } = await pendingAssignment()
  clock.now = due - 1
  hub.enableReviews()
  hub.objFlush()
  received()
  expect(hub.nextAlarm()).toBe(due)
  failNext()
  clock.now = due
  await hub.alarm(async () => true)
  expect(attempts("delivery")).toEqual([1, 2])
  expect(attempts("event")).toEqual([1, 2])
  received()
  clock.now += RelayCore.OBJ_RETRY_MS
  expect(hub.nextAlarm()).toBe(clock.now)
  await hub.alarm(async () => true)
  received(first)
  clock.now += RelayCore.OBJ_RETRY_MS
  await hub.alarm(async () => true)
  hub.objFlush()
  received(first)
})

test("a late assignment on the old core follows the pending retry and live assignment exactly once", async () => {
  const { hub, clock, due, first, prior, current, create, received } = await pendingAssignment()
  hub.enableReviews()
  expect(current()).not.toBe(prior)
  const live = create(current(), "live")
  const late = create(prior, "late")
  clock.now = due
  await hub.alarm(async () => true)
  received(first, live, late)
  clock.now += RelayCore.OBJ_RETRY_MS
  await hub.alarm(async () => true)
  hub.objFlush()
  received(first, live, late)
})

test("review recovery delivers each assignment and event once when the directory returns", async () => {
  const members = [{ id: "ana", name: "ana", role: "owner" as const }]
  const pending = Promise.withResolvers<typeof members>()
  const { hub, deps, owner, frames, link } = await chatFixture({ reviews: false, directory: () => members })
  expect((await hub.objBootstrap(owner)).capabilities).not.toContain("objectives.reviews")
  frames.length = 0
  link.frames.length = 0
  deps.objDirectory = () => pending.promise
  const bootstrap = hub.objBootstrap(owner)
  const caller = { principal: owner.member, kind: "member" as const, steward: true }
  const params = (title: string) => ({ space: "scp", kind: "issue", title, agent: "ada/laptop/impl" })
  const create = (title: string, listed: boolean) => hub.objCall(caller, "obj_create", params(title), owner.member, listed) as Promise<{ id: string }>
  const first = await create("first", true)
  const second = await create("second", true)
  const waiting = create("waiting", false)
  // biome-ignore lint/complexity/useLiteralKeys: resume a write before the directory releases both outboxes
  const prior = hub["relay"]
  hub.enableReviews()
  const live = await create("live", true)
  const late = prior.objCallAs(caller, "obj_create", params("late")) as { id: string }
  expect(frames).toEqual([])
  expect(link.pushes("deliver")).toEqual([])
  pending.resolve(members)
  expect((await bootstrap).capabilities).toContain("objectives.reviews")
  const last = await waiting
  hub.objFlush()
  const ids = [first.id, second.id, live.id, late.id, last.id]
  const seqs = frames.map(({ frame }) => Number(frame.seq))
  expect(seqs).toEqual(seqs.toSorted((a, b) => a - b))
  const events = frames.map(({ frame }) => frame.event as { item: string; type: string })
  expect(events.map((e) => [e.item, e.type])).toEqual(
    ids.flatMap((id) => [
      [id, "created"],
      [id, "assigned"],
    ]),
  )
  expect(link.pushes("deliver").map((d) => d.message.obj.item)).toEqual(ids)
})

function pauseJudge(hub: RelayHub) {
  const judging = Promise.withResolvers<void>()
  const answer = Promise.withResolvers<{ text: string }>()
  const judge = () => {
    judging.resolve()
    return answer.promise
  }
  hub.configureJudge(
    {
      mode: "enforce",
      fail: "closed",
      timeout_s: 5,
      model: { id: "test/judge", effort: "medium", key_env: "JUDGE_API_KEY" },
      budget: { per_minute: 1, per_hour: Infinity },
      boundaries: [{ from: "*", to: "*" }],
    },
    { env: { JUDGE_API_KEY: "k" }, client: () => ({ judge }) },
  )
  return {
    judging: judging.promise,
    pass: () => answer.resolve({ text: JSON.stringify({ verdict: "pass", categories: [], reason: "ok", redactions: [] }) }),
  }
}

test("an ask sent across turning review on is recorded once on the live core", async () => {
  const { hub, call, owner, item, link, frames, sql } = await chatFixture({ reviews: false })
  const { judging, pass } = pauseJudge(hub)
  // biome-ignore lint/complexity/useLiteralKeys: both cores share the same ask and delivery tables
  const current = () => hub["relay"]
  const prior = current()
  const oldRecord = spyOn(prior.objectives, "askSent")
  const oldDelivery = spyOn(prior, "delivery")
  const oldFlush = spyOn(prior, "flushObjOutbox")
  frames.length = 0
  link.frames.length = 0
  const sent = call(owner, "obj_ask", { item: item.id, text: "A or B?", client_id: "ask-1" })
  await judging
  hub.enableReviews()
  const live = current()
  expect(live).not.toBe(prior)
  const record = spyOn(live.objectives, "askSent")
  pass()
  const result = await sent
  expect(result.message).toBeString()
  expect(oldRecord).not.toHaveBeenCalled()
  expect(record).toHaveBeenCalledTimes(1)
  expect(sql.all("SELECT comment, message FROM obj_asks")).toEqual([{ comment: result.ask.id, message: result.message }])
  expect(frames).toHaveLength(1)
  hub.objFlush()
  expect(oldDelivery).not.toHaveBeenCalled()
  expect(link.pushes("deliver").map((d) => [d.message.kind, d.message.id])).toEqual([["request", result.message]])
  expect(oldFlush).not.toHaveBeenCalled()
  expect(frames.map(({ frame }) => frame.event)).toMatchObject([{ type: "asked", item: item.id }])
})

test("review recovery publishes a chat turn that finishes judging after an empty flush", async () => {
  const { hub, call, code, owner, frames, start, ready } = await chatFixture({ reviews: false })
  const entry = await start()
  await ready(entry)
  const { judging, pass } = pauseJudge(hub)
  frames.length = 0
  const send = (text: string) => call(owner, "obj_chat_send", { chat: entry.chat, text })
  const sent = send("a turn")
  await judging
  hub.enableReviews()
  hub.objFlush()
  expect(frames).toEqual([])
  pass()
  expect(await sent).toHaveProperty("id")
  hub.objFlush()
  expect(frames.map(({ frame }) => frame)).toMatchObject([{ type: "obj_chat", chat: entry.chat, message: { text: "a turn" } }])
  expect(await code(send("another turn"))).toBe("rate_limited")
})

const sourcesHello = { ...syncHello, chat_sources: true }
const source = { rev: "bc".repeat(16), harness: "claude-code", modes: ["seeded"] }
const mirrored = { address: "local/impl", kind: "agent", presence: "online", incarnation: "holder.0", harness: "codex" }

test("chat sources check a reporting link without enumerating account sockets", async () => {
  const { hub, connect, ok, start, code, scans } = await chatFixture()
  const link = connect("tok", "ana")
  await ok(link, "hello", sourcesHello)
  await ok(link, "mirror", { endpoints: [{ ...mirrored, chat_source: null }] })
  const before = scans()
  expect(await code(start())).toBe("invalid_params")
  expect(scans() - before).toBe(0)
  hub.reset()
  hub.init({ user: "ada" })
  const restored = scans()
  expect(await code(start())).toBe("invalid_params")
  expect(scans() - restored).toBe(0)
})

test("chat sources accept a delta omitting an established incarnation only", async () => {
  const { connect, ok, rpc, start } = await chatFixture()
  const link = connect("tok", "ana")
  await ok(link, "hello", sourcesHello)
  const { incarnation: _incarnation, ...view } = mirrored
  const delta = { ...view, chat_source: source }
  expect((await rpc(link, "mirror", { endpoints: [delta] })).error.data.code).toBe("invalid_params")
  await ok(link, "mirror", { full: true, endpoints: [mirrored] })
  expect((await rpc(link, "mirror", { endpoints: [{ ...delta, incarnation: null }] })).error.data.code).toBe("invalid_params")
  await ok(link, "mirror", { full: false, endpoints: [delta] })
  const moved = { ...delta, address: "local/other", was: "impl" }
  expect((await rpc(link, "mirror", { endpoints: [moved, delta] })).error.data.code).toBe("invalid_params")
  await ok(link, "mirror", { endpoints: [moved] })
  const entry = await start()
  expect(link.pushes("obj_chat")).toMatchObject([{ chat: entry.chat, endpoint: "ada/laptop/other", source_rev: source.rev }])
})

test("chat sources negotiate independently, remain private and follow each mirror transaction", async () => {
  for (const offer of [{ ...sourcesHello, objectives: false }, { ...sourcesHello, bridge: false, observe: true }, sourcesHello]) {
    const f = setup({}, undefined, true, { objectives: offer !== sourcesHello })
    expect(await f.ok(f.connect("tok", "ana"), "hello", offer)).not.toHaveProperty("chat_sources")
  }
  const { connect, ok, rpc, start, code, bridge, frames, db } = await chatFixture()
  const observer = await bridge("desk", true, "peer", "ana")
  await ok(observer, "watch")
  const link = connect("tok", "ana")
  const hello = await ok(link, "hello", { ...sourcesHello, chat_sync: false })
  expect(hello.chat_sources).toBe(true)
  expect(hello).not.toHaveProperty("chat_sync")
  expect(await code(start())).toBe("unavailable")
  const mirror = (view: object) => ok(link, "mirror", { endpoints: [view] })
  await mirror({ ...mirrored, chat_source: null })
  expect(await code(start())).toBe("invalid_params")
  expect(await mirror({ ...mirrored, chat_source: source })).toEqual({ changed: 0 })
  const report = () => db.query("SELECT report FROM hub_chat_sources").all()
  expect(report()).toEqual([{ report: JSON.stringify(source) }])
  for (const bad of [
    { ...mirrored, chat_source: { ...source, modes: ["seeded", "fork"] } },
    { ...mirrored, chat_source: { ...source, modes: ["fork", "fork"] } },
    { ...mirrored, chat_source: { ...source, modes: [] } },
    { ...mirrored, chat_source: { ...source, harness: "bad!" } },
    { ...mirrored, chat_source: { ...source, rev: source.rev.toUpperCase() } },
    { ...mirrored, chat_source: { ...source, session: "private" } },
    { ...mirrored, chat_source: source, incarnation: "none" },
    { address: "local/", kind: "human", chat_source: null },
  ]) {
    expect((await rpc(link, "mirror", { endpoints: [mirrored, bad] })).error.data.code).toBe("invalid_params")
    expect(report()).toEqual([{ report: JSON.stringify(source) }])
  }
  await mirror(mirrored)
  expect(await code(start())).toBe("unavailable")
  await mirror({ ...mirrored, address: "local/other", was: "impl", chat_source: source })
  const entry = await start()
  expect(link.pushes("obj_chat")).toMatchObject([{ chat: entry.chat, endpoint: "ada/laptop/other", source_rev: source.rev, mode: "seeded" }])
  expect(db.query("SELECT harness, mode FROM obj_chats").all()).toEqual([{ harness: "claude-code", mode: "seeded" }])
  const peer = connect("more", "ana")
  await ok(peer, "hello", { ...syncHello, machine: "more" })
  expect(observer.pushes("endpoints").length).toBeGreaterThan(0)
  expect(JSON.stringify([observer.frames, peer.frames, frames, db.query("SELECT * FROM audit").all()])).not.toMatch(/chat_source|source_rev|bcbcbcbcbcbc/)
  await mirror({ ...mirrored, address: "local/other", incarnation: "replacement.0" })
  expect(await code(start())).toBe("unavailable")
})

test("chat sources expire at full mirror completion, disconnect, replacement and rebind", async () => {
  const { hub, connect, ok, start, code, db } = await chatFixture()
  const link = connect("tok", "ana")
  await ok(link, "hello", sourcesHello)
  const endpoints = [{ ...mirrored, chat_source: null }]
  await ok(link, "mirror", { endpoints })
  const part = (part: number) => ok(link, "mirror", { endpoints: [], full: part === 1, sync: { id: "s", part, parts: 2 } })
  await ok(link, "mirror", { endpoints: [], sync: { id: "late", part: 2, parts: 2 } })
  await part(1)
  expect(await code(start())).toBe("invalid_params")
  await part(2)
  expect(await code(start())).toBe("unavailable")
  await ok(link, "mirror", { endpoints: [{ ...mirrored, chat_source: source }] })
  const back = connect("tok", "ana")
  await ok(back, "hello", sourcesHello)
  await hub.message(link, JSON.stringify({ id: 501, method: "mirror", params: { endpoints } }))
  expect(await code(start())).toBe("unavailable")
  await ok(back, "mirror", { endpoints })
  back.close()
  hub.closed(back)
  expect(await code(start())).toBe("unavailable")
  expect(db.query("SELECT * FROM hub_chat_sources").all()).toEqual([])
  hub.revoke({ tokenId: "tok" })
  const rebound = connect("new", "ana")
  await ok(rebound, "hello", sourcesHello)
  expect(await code(start())).toBe("unavailable")
  const legacy = connect("new", "ana")
  await ok(legacy, "hello", syncHello)
  await start()
  expect(legacy.pushes("obj_chat")[0]).not.toHaveProperty("source_rev")
})

test("chat sources recheck the selected report before pinning and dispatching a committed start", async () => {
  const { connect, ok, start, db } = await chatFixture()
  const link = connect("tok", "ana")
  await ok(link, "hello", sourcesHello)
  await ok(link, "mirror", { endpoints: [{ ...mirrored, chat_source: source }] })
  db.run("CREATE TRIGGER lose_source AFTER INSERT ON obj_chats BEGIN UPDATE endpoints SET incarnation = 'other.0' WHERE id = NEW.source; END")
  const entry = await start()
  expect(link.pushes("obj_chat")).toEqual([])
  expect(db.query("SELECT state FROM obj_chats WHERE id = ?").get(entry.chat)).toEqual({ state: "failed" })
  expect(db.query("SELECT * FROM hub_chat_binding").all()).toEqual([])
})

test("chat sync reads starting and ready in input order without refreshing idle time, scoped to the endpoint and machine", async () => {
  const { link, start, ready, states, bridge, clock, db } = await chatFixture()
  const first = await start()
  const second = await start()
  await ready(first)
  clock.now += 60_000
  expect(await states(link, second, probe, first)).toEqual(["starting", "unknown", "ready"])
  expect(await states(link, { ...first, endpoint: first.endpoint === probe.endpoint ? "chat-123456" : probe.endpoint })).toEqual(["unknown"])
  const other = await bridge("desk", true, "desk", "ana", true)
  expect(await states(other, first, second)).toEqual(["unknown", "unknown"])
  expect(db.query("SELECT DISTINCT last_at FROM obj_chats").all()).toEqual([{ last_at: START }])
})

for (const reason of ["explicit", "idle", "failed"]) {
  test(`chat sync recovers an offline ${reason} stop after restart for exactly 24 hours`, async () => {
    const { hub, link, start, ready, end, states, bridge, clock, db } = await chatFixture()
    const entry = await start()
    await ready(entry)
    link.close()
    hub.closed(link)
    clock.now += 6 * 3_600_000 + 1
    if (reason === "explicit") await end(entry)
    else if (reason === "idle") await hub.alarm(async () => true)
    else await hub.objCall({ principal: "system", kind: "human", steward: true }, "obj_chat_failed", { chat: entry.chat, reason: "launcher failed" }, "system")
    expect(link.pushes("obj_chat_end")).toEqual([])
    hub.reset()
    hub.init({ user: "ada" })
    const back = await bridge("laptop", true, "tok", "ana", true)
    expect(await states(back, entry)).toEqual(["stop"])
    clock.now += 86_400_000 - 1
    expect(await states(back, entry)).toEqual(["stop"])
    clock.now++
    expect(await states(back, entry)).toEqual(["unknown"])
    await hub.alarm(async () => true)
    expect(db.query("SELECT * FROM hub_chat_binding").all()).toEqual([])
    expect(db.query("SELECT ended_at FROM obj_chats").get()).toEqual({ ended_at: START + 6 * 3_600_000 + 1 })
  })
}

test("chat sync recovers an offline stop after restart and thread purge", async () => {
  const { hub, link, start, ready, end, states, bridge, member, call, db, sql } = await chatFixture()
  const entry = await start()
  await ready(entry)
  await call(member("ana", "owner"), "obj_chat_send", { chat: entry.chat, text: "a turn" })
  link.close()
  hub.closed(link)
  await end(entry)
  expect(link.pushes("obj_chat_end")).toEqual([])
  hub.reset()
  hub.init({ user: "ada" })
  const thread = `chat:${entry.chat}`
  const messages = () => db.query("SELECT id FROM messages WHERE thread = ?").all(thread)
  expect(messages()).toHaveLength(1)
  new RelayCore(sql, { hash: sha256Hex }).objPurgeThread(thread)
  expect(messages()).toEqual([])
  const back = await bridge("laptop", true, "tok", "ana", true)
  expect(await states(back, entry)).toEqual(["stop"])
})

test("immediate stops follow the pin across reconnect, never across rebinding or a stale socket", async () => {
  const { link, bridge, start, end, states, hub } = await chatFixture()
  const first = await start()
  const second = await start()
  const back = await bridge("laptop", true, "tok", "ana", true)
  expect(link.conn.role).toBe("new")
  await hub.message(link, JSON.stringify({ id: 99, method: syncMethod, params: { chats: [first] } }))
  expect(link.frames.some((f) => f.id === 99)).toBe(false)
  await end(first)
  expect(back.pushes("obj_chat_end")).toEqual([first])
  hub.revoke({ tokenId: "tok" })
  const rebound = await bridge("laptop", true, "next", "ana", true)
  expect(await states(rebound, first, second)).toEqual(["unknown", "unknown"])
  await end(second)
  expect(rebound.pushes("obj_chat_end")).toEqual([])
})

test("a legacy launch keeps immediate end on upgrade but has no sync pin", async () => {
  const { bridge, start, end, states, db } = await chatFixture({ sync: false })
  const entry = await start()
  const back = await bridge("laptop", true, "tok", "ana", true)
  expect(await states(back, entry)).toEqual(["unknown"])
  expect(db.query("SELECT * FROM hub_chat_binding").all()).toEqual([])
  await end(entry)
  expect(back.pushes("obj_chat_end")).toEqual([entry])
})

test("a repeated start accepts an existing pin only for the same binding and never rewrites it", async () => {
  const { link, db, start, states, bridge } = await chatFixture()
  const original = link.conn.grantBinding
  db.run(`CREATE TABLE previous_binding AS SELECT grant_binding FROM machines WHERE name = 'laptop'`)
  db.run(`CREATE TRIGGER pin_before_dispatch AFTER INSERT ON obj_chats BEGIN
            INSERT INTO hub_chat_binding SELECT NEW.id, grant_binding FROM previous_binding;
          END`)
  db.run(`CREATE TRIGGER reject_repin BEFORE INSERT ON hub_chat_binding WHEN EXISTS (SELECT 1 FROM hub_chat_binding WHERE chat = NEW.chat)
          BEGIN SELECT RAISE(ABORT, 'repeated pin'); END`)
  const first = await start()
  expect(link.pushes("obj_chat").map((p) => p.chat)).toEqual([first.chat])
  expect(await states(link, first)).toEqual(["starting"])
  const rebound = await bridge("laptop", true, "tok", "bo", true)
  const second = await start()
  expect(rebound.pushes("obj_chat")).toEqual([])
  expect(await states(rebound, second)).toEqual(["unknown"])
  expect(db.query("SELECT * FROM hub_chat_binding ORDER BY chat").all()).toEqual([first, second].map(({ chat }) => ({ chat, binding: original })))
})

for (const field of ["source", "endpoint"]) {
  test(`a changed chat ${field} prevents pinning and dispatch`, async () => {
    const { link, db, start } = await chatFixture()
    db.run(`CREATE TRIGGER change_chat AFTER INSERT ON obj_chats BEGIN
              UPDATE obj_chats SET ${field} = NEW.${field} || 'x' WHERE id = NEW.id;
            END`)
    const entry = await start()
    expect(db.query("SELECT * FROM hub_chat_binding").all()).toEqual([])
    expect(link.pushes("obj_chat")).toEqual([])
    expect(db.query("SELECT state FROM obj_chats WHERE id = ?").get(entry.chat)).toEqual({ state: "failed" })
  })
}

for (const state of ["ready", "ended"]) {
  test(`a replayed start leaves a pinned ${state} chat alone`, async () => {
    const { link, db, start } = await chatFixture()
    db.run(`CREATE TRIGGER advance_chat AFTER INSERT ON obj_chats BEGIN
              INSERT INTO hub_chat_binding SELECT NEW.id, grant_binding FROM machines WHERE name = NEW.machine;
              UPDATE obj_chats SET state = '${state}' WHERE id = NEW.id;
            END`)
    const entry = await start()
    expect(link.pushes("obj_chat")).toEqual([])
    expect(db.query("SELECT state FROM obj_chats WHERE id = ?").get(entry.chat)).toEqual({ state })
  })
}

test("a negotiated link must still own its machine at start and sync", async () => {
  const { link, db, start, rpc } = await chatFixture()
  db.run("UPDATE machines SET grant_binding = 'replaced' WHERE name = 'laptop'")
  const entry = await start()
  expect(link.pushes("obj_chat")).toEqual([])
  expect(db.query("SELECT state FROM obj_chats WHERE id = ?").get(entry.chat)).toEqual({ state: "failed" })
  expect((await rpc(link, syncMethod, { chats: [entry] })).error.data.code).toBe("unauthorized")
})

test("a failed pin fails the launch, and a failed sync read is unavailable", async () => {
  const { link, db, start, rpc } = await chatFixture()
  db.run("CREATE TRIGGER reject_pin BEFORE INSERT ON hub_chat_binding BEGIN SELECT RAISE(ABORT, 'no pin'); END")
  const entry = await start()
  expect(link.pushes("obj_chat")).toEqual([])
  expect(db.query("SELECT state FROM obj_chats WHERE id = ?").get(entry.chat)).toEqual({ state: "failed" })
  db.run("DROP TABLE hub_chat_binding")
  expect((await rpc(link, syncMethod, { chats: [entry] })).error.data.code).toBe("unavailable")
})

const required = { mode: "required", reviewer: "either" }
const rootView = (handle: string, parent_addr: string | null = null) => ({
  address: `local/${handle}`,
  kind: "agent",
  harness: "codex",
  presence: "online",
  depth: 0,
  parent_ep: null,
  parent_addr,
})

async function reviewHub(access = "org_write") {
  const members: { id: string; name: string; role: "owner" | "member" | "admin"; since: number }[] = [
    { id: "m", name: "M", role: "owner" as const, since: 1 },
    { id: "n", name: "N", role: "member" as const, since: 2 },
  ]
  const f = setup({}, () => members)
  const m = f.member("m", "owner")
  const n = f.member("n")
  const call = (method: string, params: Record<string, unknown> = {}) => f.call(m, method, params)
  const space = await call("obj_space_create", { slug: "work", key: "W", access, settings: { review: required } })
  const create = (extra = {}) => call("obj_create", { space: space.id, title: "Work", kind: "issue", ...extra })
  const request = async (item: string, reviewer: string, extra = {}) => {
    const { version, material, latest_id } = await call("obj_reviews", { item })
    return (await call("obj_review_request", { item, reviewer, if_version: version, if_material: material, if_review: latest_id, ...extra })).review
  }
  const link = async (machine: string, actor: string, token = machine, scoped = false) => {
    const socket = f.connect(token, actor, { role: members.find((m) => m.id === actor)!.role, scoped })
    await f.ok(socket, "hello", { protocol: PROTOCOL, machine, bridge: true, objectives: true })
    await f.ok(socket, "mirror", { full: true, endpoints: [{ address: "local/", kind: "human" }, rootView("impl")] })
    await f.ok(socket, "subscribe")
    return socket
  }
  const deny = async (item: string, reviewer: string) => {
    await expect(request(item, reviewer)).rejects.toMatchObject({ code: "scope_refused", reason: "review_ineligible" })
  }
  const decide = (r: any, extra = {}) => ({ item: r.item, review: r.id, decision: "approved", ...extra })
  const approve = (r: any) => f.call(n, "obj_review_decide", decide(r))
  return { ...f, m, n, members, space, create, request, link, deny, decide, approve, asM: call }
}

async function bridgedRequest(f: Awaited<ReturnType<typeof reviewHub>>, item: string) {
  const sender = await f.link("source", "m")
  const forward = (method: string, params: object) => f.ok(sender, "obj_forward", { from: "", method, params })
  const { version, material, latest_id } = await forward("obj_reviews", { item })
  const params = {
    item,
    reviewer: "mb_n",
    if_version: version,
    if_material: material,
    if_review: latest_id,
    client_id: "request",
    request_note: "private context",
  }
  return () => forward("obj_review_request", params)
}

test("an objectives-only bridge cannot bypass a required close", async () => {
  const { create, request, link, ok, rpc, approve, asM, sql } = await reviewHub()
  const sender = await link("source", "m")
  const { id: item } = await create()
  const round = await request(item, "mb_n")
  const close = { method: "obj_update", params: { item, set: { state: "done" } } }
  const snapshot = () => ({
    items: sql.all("SELECT id, state, version FROM obj_items"),
    spaces: sql.all("SELECT seq, next_number FROM obj_spaces"),
    rounds: sql.all("SELECT * FROM obj_reviews"),
    events: sql.all("SELECT * FROM obj_events"),
    inbox: sql.all("SELECT * FROM obj_notifs"),
  })
  const before = snapshot()
  const reason = { code: "scope_refused", reason: "review_required" }
  expect((await rpc(sender, "obj_forward", { from: "", ...close })).error.data).toEqual(reason)
  const createOp = { method: "obj_create", params: { space: "work", kind: "issue", title: "Other" } }
  const batch = { from: "", method: "obj_batch", params: { ops: [createOp, close] } }
  expect((await rpc(sender, "obj_forward", batch)).error.data).toEqual({ ...reason, op: 1 })
  expect(snapshot()).toEqual(before)
  await approve(round)
  const result = await ok(sender, "obj_forward", { from: "", ...close })
  expect(result.state).toBe("done")
  expect((await asM("obj_reviews", { item })).reviews).toMatchObject([{ id: round.id, used_version: result.version }])
  await asM("obj_update", { item, set: { state: "in_progress" } })
  expect((await rpc(sender, "obj_forward", { from: "", ...close })).error.data).toEqual(reason)
})

test("a stale HTTP role and observer cannot spend a bridged approval", async () => {
  const f = await reviewHub("private")
  const { members, create, link, connect, ok, rpc, n, deps, decide, call, asM, hub, frames } = f
  members[1]!.role = "admin"
  const { id: item } = await create()
  const voter = await link("voter", "n")
  const observer = connect("read", "n", { role: "admin" })
  await ok(observer, "hello", { protocol: PROTOCOL, observe: true })
  const request = await bridgedRequest(f, item)
  const { review } = await request()
  const params = decide(review)
  const pause = Promise.withResolvers<typeof members>()
  deps.objDirectory = () => pause.promise
  const vote = rpc(voter, "obj_forward", { from: "", method: "obj_review_decide", params })
  members[1]!.role = "member"
  pause.resolve(members)
  expect((await vote).error.data.code).toBe("not_found")
  deps.objDirectory = () => members
  await expect(call({ ...n, role: "admin" }, "obj_reviews", { item })).rejects.toMatchObject({ code: "not_found" })
  expect((await rpc(observer, "obj_reviews", { item })).error.data.code).toBe("not_found")
  members[1]!.role = "admin"
  expect((await ok(observer, "obj_reviews", { item })).reviews).toHaveLength(1)
  expect((await rpc(observer, "obj_review_decide", params)).error.data.code).toBe("unauthorized")
  await expect(call({ ...n, scoped: true }, "obj_review_decide", params)).rejects.toMatchObject({ code: "unauthorized" })
  const scoped = await link("limited", "n", "device", true)
  const attempt = { from: "", method: "obj_review_decide", params }
  expect((await rpc(scoped, "obj_forward", attempt)).error.data.code).toBe("unauthorized")
  expect((await rpc(voter, "obj_forward", { ...attempt, narrow: true })).error.data.code).toBe("unauthorized")
  const wait = Promise.withResolvers<typeof members>()
  deps.objDirectory = () => wait.promise
  const signed = hub.objRpc({ ...n, credential: "session" }, { jsonrpc: "2.0", id: 1, method: "obj_review_decide", params })
  hub.endCredential("session")
  wait.resolve(members)
  expect(await signed).toMatchObject({ error: { data: { code: "unauthorized" } } })
  expect((await asM("obj_reviews", { item })).reviews).toMatchObject([{ decision: null, used_version: null, dismissal: "ineligible" }])
  expect(frames.filter(({ frame }) => (frame.event as any)?.changes?.review?.to?.dismissal === "ineligible")).toHaveLength(1)
})

test("retry of a bridged review event rechecks readers", async () => {
  const f = await reviewHub("private")
  const { create, asM, deps, hub, m, n, frames, sql, members, clock } = f
  members[1]!.role = "admin"
  const { id: item, address } = await create()
  const request = await bridgedRequest(f, item)
  const emit = deps.objDashboard!
  let held = true
  let failures = 0
  const delivered: { reader: string; event: unknown }[] = []
  deps.objDashboard = (frame, sees, render) => {
    if ((frame.event as any)?.changes?.review?.to?.state === "requested") {
      if (held) {
        failures++
        throw new Error("offline")
      }
      for (const reader of [m, { ...n, role: "admin" }]) {
        if (!sees(reader)) continue
        delivered.push({ reader: reader.member, event: render!(reader) })
      }
    }
    emit(frame, sees, render)
  }
  const first = await request()
  expect(failures).toBeGreaterThan(0)
  expect(sql.all("SELECT id FROM obj_reviews")).toEqual([{ id: first.review.id }])
  members[1]!.role = "member"
  expect(delivered).toEqual([])
  held = false
  await asM("obj_reviews", { item })
  expect((await request()).review.id).toBe(first.review.id)
  clock.now += RelayCore.OBJ_RETRY_MS
  hub.objFlush()
  expect(delivered.map((d) => d.reader)).toEqual([m.member])
  expect(JSON.stringify({ frames, delivered })).not.toContain("private context")
  const reopened = new RelayHub(deps)
  reopened.init({ user: address.split("/")[0] })
  const history = await reopened.objRpc(m, { jsonrpc: "2.0", id: 1, method: "obj_reviews", params: { item } })
  expect(history).toMatchObject({ result: { reviews: [{ id: first.review.id, request_note: "private context" }] } })
  expect(sql.all("SELECT id FROM obj_reviews")).toEqual([{ id: first.review.id }])
  expect(delivered.map((d) => d.reader)).toEqual([m.member])
})

test("hub reviews require transactions and warn only a sole human", async () => {
  for (const ready of [true, false]) {
    const { hub, member, ok, connect, call, sql } = setup({}, () => [{ id: "m", name: "M", role: "owner", since: 1 }], ready)
    const m = member("m", "owner")
    const hello = await ok(connect("tok", "m"), "hello", { protocol: PROTOCOL, observe: true })
    for (const info of [hello, await hub.objBootstrap(m)]) expect(info.capabilities.includes("objectives.reviews")).toBe(ready)
    if (!ready) continue
    await call(m, "obj_space_create", { slug: "work", key: "W", settings: { review: required } })
    expect(sql.all("SELECT summary FROM obj_events")[0]!.summary).toContain("second human")
  }
  const { sql } = await reviewHub()
  expect(sql.all("SELECT summary FROM obj_events")[0]!.summary).not.toContain("second human")
})

test("P1/P4/P7 same binder on two machines stays excluded through release, rename and rebind", async () => {
  const { ok, link, asM, hub, members, create, request, deny, approve, decide, sql } = await reviewHub()
  const x = await link("x", "m")
  await link("y", "m")
  const z = await link("z", "n")
  const { id } = await ok(x, "obj_forward", { from: "impl", method: "obj_create", params: { space: "work", kind: "issue", title: "X", agent: "me" } })
  for (const stage of ["assigned", "released", "renamed"]) {
    if (stage === "released") await asM("obj_release", { agent: "ada/x/impl", to: "none" })
    if (stage === "renamed") await ok(x, "mirror", { endpoints: [{ ...rootView("new"), was: "impl" }] })
    for (const reviewer of ["mb_m", "ada/x/me", "ada/y/me", "ada/y/impl", "ada/"]) await deny(id, reviewer)
    expect((await approve(await request(id, "mb_n"))).review.state).toBe("approved")
    const r = await request(id, "ada/z/impl")
    expect((await ok(z, "obj_forward", { from: "impl", method: "obj_review_decide", params: decide(r) })).review.state).toBe("approved")
  }
  const other = await create({ agent: "ada/x/new" })
  await request(other.id, "mb_n")
  hub.revoke({ tokenId: "x" })
  members[1]!.role = "admin"
  const rebound = await link("x", "n", "new-token")
  await ok(rebound, "mirror", { endpoints: [rootView("new")] })
  for (const item of [other.id, id]) {
    for (const reviewer of ["mb_m", "ada/y/me", "ada/y/impl", "ada/x/me", "mb_n"]) await deny(item, reviewer)
  }
  expect((await asM("obj_reviews", { item: other.id })).reviews[0].dismissal).toBe("ineligible")
  expect(JSON.parse(String(sql.all("SELECT review_contributors FROM obj_items WHERE id = ?", other.id)[0]!.review_contributors)).sort()).toEqual([
    "mb_m",
    "mb_n",
  ])
})

test("B1 binding survives spoofed inputs, foreign links and a stale socket", async () => {
  const { link, create, request, rpc, ok, connect, decide, deny, asM, sql } = await reviewHub()
  const x = await link("x", "m")
  const z = await link("z", "n")
  const item = await create()
  const round = await request(item.id, "ada/z/impl")
  const vote = { from: "impl", method: "obj_review_decide", params: decide(round) }
  await ok(x, "mirror", { endpoints: [{ ...rootView("impl"), address: "ada/z/impl" }] })
  expect((await rpc(x, "obj_forward", vote)).error.data.code).toBe("scope_refused")
  expect((await rpc(x, "obj_forward", { ...vote, from: "z/impl" })).error.data.code).toBe("invalid_params")
  expect((await rpc(x, "mirror", { endpoints: [rootView("impl", "foreign/z/impl")] })).error.data.code).toBe("invalid_params")
  await ok(x, "mirror", { endpoints: [rootView("impl", "z/impl")] })
  await deny(item.id, "ada/x/impl")
  const direct = connect("claim", "m")
  await ok(direct, "hello", { protocol: PROTOCOL, machine: "direct", claim: { handle: "lead" } })
  for (const field of ["controller", "principal"]) {
    const params = decide(round, { [field]: "mb_n" })
    expect((await rpc(direct, "obj_review_decide", params)).error.data.code).toBe("invalid_params")
  }
  await deny(item.id, "ada/direct/lead")
  const stale = new FakeSocket({ ...structuredClone(z.conn), id: "stale" }, new Set())
  await link("z", "m", "z")
  expect((await rpc(stale, "obj_forward", vote)).error.data.code).toBe("unauthorized")
  expect((await rpc(stale, "mirror", { endpoints: [rootView("forged")] })).error.data.code).toBe("unauthorized")
  expect(sql.all("SELECT id FROM endpoints WHERE remote = 'z/forged'")).toEqual([])
  expect((await asM("obj_reviews", { item: item.id })).reviews[0]).toMatchObject({ decision: null, dismissal: "ineligible" })
})

test("hub review placement follows cross-machine workers, rejects dangling and cyclic roots and reconciles intermediate moves", async () => {
  const { link, create, request, ok, deny, asM } = await reviewHub()
  const x = await link("x", "m")
  const y = await link("y", "m")
  const z = await link("z", "n")
  await ok(x, "mirror", { endpoints: [rootView("impl", "y/impl")] })
  const item = await create({ agent: "ada/x/impl" })
  await request(item.id, "ada/z/impl")
  await ok(y, "mirror", { endpoints: [rootView("impl", "z/impl")] })
  await deny(item.id, "ada/z/impl")
  expect((await asM("obj_reviews", { item: item.id })).reviews[0].dismissal).toBe("ineligible")
  await request(item.id, "mb_n")
  const other = await create()
  for (const parent of ["x/impl", "absent/impl"]) {
    await ok(z, "mirror", { endpoints: [rootView("impl", parent)] })
    await deny(other.id, "ada/z/impl")
  }
  await ok(z, "mirror", { endpoints: [rootView("impl")] })
  expect((await request(other.id, "ada/z/impl")).state).toBe("requested")
})

test("item replies reach a machine human through its member until that member loses access", async () => {
  const { link, create, asM, ok } = await reviewHub("private")
  const laptop = await link("laptop", "n")
  const server = await link("server", "m")
  for (const principal of ["mb_n", "ada/server/impl"]) await asM("obj_space_member", { space: "work", principal, role: "member" })
  const { id } = await create({ agent: "ada/server/impl" })
  const ask = async () => {
    const result = await ok(laptop, "obj_forward", { from: "", method: "obj_ask", params: { item: id, text: "A or B?" } })
    return server.pushes("deliver").find((d) => d.message.id === result.message).message
  }
  const reply = (message: any) => ok(server, "forward", { from: "impl", params: { to: message.from.address, kind: "reply", reply_to: message.id, body: "B" } })
  const first = await reply(await ask())
  const delivered = () => laptop.pushes("deliver").filter((d) => d.message.kind === "reply")
  expect(delivered()).toMatchObject([{ endpoint: "laptop/", message: { id: first.id, thread: `obj:${id}` } }])
  laptop.frames.length = 0
  await ok(laptop, "subscribe")
  expect(delivered()).toHaveLength(1)
  const second = await ask()
  await asM("obj_space_member", { space: "work", principal: "mb_n", remove: true })
  laptop.frames.length = 0
  await reply(second)
  await ok(laptop, "subscribe")
  expect(delivered()).toEqual([])
})

async function queuedItemReply() {
  const { link, connect, ok, asM, create, sql, deps, members } = await reviewHub("private")
  const server = await link("server", "m")
  const client = connect("client", "n")
  await ok(client, "hello", { protocol: PROTOCOL, machine: "desk", claim: { handle: "lead" } })
  const membership = { space: "work", principal: "ada/desk/lead" }
  await asM("obj_space_member", { ...membership, role: "member" })
  await asM("obj_space_member", { space: "work", principal: "ada/server/impl", role: "member" })
  const item = await create()
  const thread = `obj:${item.id}`
  const { id } = await ok(client, "ask", { to: "server/impl", body: "Ready?", thread })
  const reply = await ok(server, "forward", { from: "impl", params: { to: "desk/lead", kind: "reply", reply_to: id, body: "Yes" } })
  const unread = () => sql.all("SELECT seq FROM deliveries WHERE message_id = ? AND acked_at IS NULL", reply.id)
  return { ok, client, id, reply, thread, unread, asM, membership, deps, members }
}

test("ask_wait refreshes the directory before returning an item reply", async () => {
  const { ok, client, id, deps, members, unread } = await queuedItemReply()
  let reads = 0
  deps.objDirectory = () => {
    reads++
    return members.filter((m) => m.id !== "n")
  }
  expect(await ok(client, "ask_wait", { id })).toEqual({ id, pending: true })
  expect(reads).toBe(1)
  expect(unread()).toHaveLength(1)
})

test("ask_wait leaves an item reply unread until the agent regains space access", async () => {
  const { ok, client, id, reply, thread, unread, asM, membership } = await queuedItemReply()
  await asM("obj_space_member", { ...membership, remove: true })
  expect(await ok(client, "ask_wait", { id })).toEqual({ id, pending: true })
  expect(unread()).toHaveLength(1)
  await asM("obj_space_member", { ...membership, role: "member" })
  expect(await ok(client, "ask_wait", { id })).toMatchObject({ id, reply: { id: reply.id, thread } })
  expect(unread()).toHaveLength(0)
})

test("an obj-prefixed thread without an item remains ordinary agent mail", async () => {
  const { link, ok, connect } = await reviewHub()
  const x = await link("x", "m")
  const y = connect("client", "n")
  await ok(y, "hello", { protocol: PROTOCOL, machine: "desk", claim: { handle: "lead" } })
  const { id } = await ok(x, "forward", { from: "impl", params: { to: "desk/lead", body: "plain", thread: "obj:planning" } })
  expect((await ok(y, "inbox")).messages).toMatchObject([{ id, thread: "obj:planning" }])
  expect((await ok(y, "message", { id })).message.id).toBe(id)
})

test("an ask at bridge grant expiry succeeds before the alarm and replays on reconnect", async () => {
  const { bridge, member, call, clock } = setup()
  const server = await bridge("server", true, "tok_s", "n")
  const owner = member("m", "owner")
  await call(owner, "obj_space_create", { slug: "work", key: "W", access: "org_write" })
  const { id } = await call(owner, "obj_create", { space: "work", kind: "issue", title: "Work", agent: "ada/server/impl" })
  clock.now = server.conn.grant.expiresAt
  const result = await call(owner, "obj_ask", { item: id, text: "A or B?" })
  expect(result.error).toBeUndefined()
  expect(result.message).toEqual(expect.any(String))
  expect(server.closeCode).toBe(4001)
  expect(server.pushes("deliver").some((d) => d.message.id === result.message)).toBe(false)
  const fresh = await bridge("server", true, "tok_s", "n")
  expect(fresh.pushes("deliver").filter((d) => d.message.id === result.message)).toHaveLength(1)
})

test("a changed machine binding takes precedence over bridge grant expiry", async () => {
  const { bridge, db, clock, rpc } = setup()
  const server = await bridge("server", true, "tok_s", "n")
  db.run("UPDATE machines SET grant_binding = 'replaced' WHERE name = 'server'")
  clock.now = server.conn.grant.expiresAt
  expect((await rpc(server, "subscribe")).error.data.code).toBe("unauthorized")
  expect(server.closeCode).toBeUndefined()
})

test("a stale bridge cannot interrupt an ask to the current bridge", async () => {
  const { connect, link, create, asM } = await reviewHub()
  const stale = connect("obsolete", "m")
  const server = await link("server", "n")
  const { id } = await create({ agent: "ada/server/impl" })
  Object.assign(stale.conn, { ...server.conn, id: stale.conn.id, grant: stale.conn.grant })
  const result = await asM("obj_ask", { item: id, text: "A or B?" })
  expect(result.message).toEqual(expect.any(String))
  expect(stale.pushes("deliver")).toEqual([])
  expect(server.pushes("deliver").filter((d) => d.message.id === result.message)).toHaveLength(1)
})

test("adopting an unknown membership incarnation preserves rounds and mail until a real rejoin", async () => {
  const { link, create, request, sql, members, asM } = await reviewHub()
  await link("z", "n")
  const { id } = await create()
  const round = await request(id, "ada/z/impl")
  const mail = () => sql.all("SELECT seq FROM deliveries WHERE endpoint = ? AND acked_at IS NULL", round.reviewer)
  const queued = mail()
  expect(queued.length).toBeGreaterThan(0)
  sql.all("UPDATE obj_member_names SET since = NULL WHERE id = 'mb_n'")
  const history = async () => (await asM("obj_reviews", { item: id })).reviews[0]
  expect(await history()).toMatchObject({ state: "requested" })
  expect(sql.all("SELECT since FROM obj_member_names WHERE id = 'mb_n'")).toEqual([{ since: members[1]!.since }])
  expect(mail()).toEqual(queued)
  members[1]!.since++
  expect(await history()).toMatchObject({ state: "dismissed", dismissal: "ineligible" })
  expect(mail()).toEqual([])
})

test("P12 hub directory incarnation dismisses pending and approved rounds across an unseen removal", async () => {
  const { members, create, link, asM, request, approve } = await reviewHub()
  await link("z", "n")
  const a = await create()
  const b = await create()
  const c = await create()
  await request(a.id, "mb_n")
  await approve(await request(b.id, "mb_n"))
  await request(c.id, "ada/z/impl")
  members[1]!.since++
  await expect(asM("obj_update", { item: b.id, set: { state: "done" } })).rejects.toMatchObject({ reason: "review_required" })
  for (const item of [a, b, c]) {
    const [r] = (await asM("obj_reviews", { item: item.id })).reviews
    expect(r).toMatchObject({ state: "dismissed", dismissal: "ineligible" })
    expect((await request(item.id, "mb_n")).id).not.toBe(r.id)
  }
})

test("overlapping objectives calls share a directory read and refresh again on the next call", async () => {
  const { hub, deps, m, members, asM } = await reviewHub()
  const pending = Promise.withResolvers<typeof members>()
  let reads = 0
  deps.objDirectory = () => {
    reads++
    return pending.promise
  }
  const calls = [hub.objBootstrap(m), asM("obj_spaces")]
  pending.resolve(members)
  await Promise.all(calls)
  expect(reads).toBe(1)
  await asM("obj_spaces")
  expect(reads).toBe(2)
})

test("overlapping mirrors share the directory without reversing holder replacements", async () => {
  const { deps, link, ok, sql, members } = await reviewHub()
  const z = await link("z", "n")
  const pending = Promise.withResolvers<typeof members>()
  let reads = 0
  deps.objDirectory = () => {
    reads++
    return pending.promise
  }
  const mirror = (incarnation: string) => ok(z, "mirror", { endpoints: [{ ...rootView("impl"), incarnation }] })
  const calls = [mirror("first.0"), mirror("next.0")]
  pending.resolve(members)
  await Promise.all(calls)
  expect(reads).toBe(1)
  expect(sql.all("SELECT incarnation FROM endpoints WHERE remote = 'z/impl'")).toEqual([{ incarnation: "next.0" }])
})

test("out-of-order directory reads across a revocation both use the newer membership", async () => {
  const { hub, deps, m, members, sql } = await reviewHub()
  const pending = Promise.withResolvers<typeof members>()
  deps.objDirectory = () => pending.promise
  const first = hub.objBootstrap(m)
  hub.revoke({ actorId: "n" })
  deps.objDirectory = () => [{ ...members[0]!, name: "New" }]
  const second = await hub.objBootstrap(m)
  pending.resolve(members)
  for (const result of [await first, second]) expect(result).toMatchObject({ member: { name: "New" } })
  expect(sql.all("SELECT role FROM obj_member_names WHERE id = 'mb_n'")).toEqual([{ role: "ended" }])
})

test("a review and a dashboard share one fresh directory read after a revocation", async () => {
  const { hub, deps, members, create, request, approve, code, m, sql } = await reviewHub()
  members.push({ id: "z", name: "Z", role: "member", since: 3 })
  const round = await request((await create()).id, "mb_n")
  const pending = Promise.withResolvers<typeof members>()
  const owner = { ...members[0]!, name: "New" }
  let reads = 0
  deps.objDirectory = () => (++reads === 1 ? pending.promise : [owner])
  const vote = code(approve(round))
  const dashboard = hub.objBootstrap(m)
  hub.revoke({ actorId: "z" })
  pending.resolve([owner, members[2]!])
  expect(await vote).toBe("not_found")
  expect(await dashboard).toMatchObject({ member: { name: "New" } })
  expect(reads).toBe(2)
  expect(sql.all("SELECT decision, dismissal FROM obj_reviews")).toEqual([{ decision: null, dismissal: "ineligible" }])
  expect(sql.all("SELECT role FROM obj_member_names WHERE id = 'mb_z'")).toEqual([{ role: "ended" }])
})

test("a discarded directory read cannot clear an outage for a waiting review", async () => {
  const { hub, deps, members, create, request, approve, code, m, sql } = await reviewHub()
  members.push({ id: "z", name: "Z", role: "member", since: 3 })
  const round = await request((await create()).id, "mb_n")
  deps.objDirectory = () => Promise.reject(new Error("offline"))
  expect(await code(hub.objBootstrap(m))).toBe("unavailable")
  const pending = Promise.withResolvers<typeof members>()
  deps.objDirectory = () => pending.promise
  const dashboard = code(hub.objBootstrap(m))
  const vote = code(approve(round))
  hub.revoke({ actorId: "z" })
  pending.resolve(members)
  expect(await Promise.all([dashboard, vote])).toEqual(["unavailable", "unavailable"])
  expect(sql.all("SELECT state, decision FROM obj_reviews")).toEqual([{ state: "requested", decision: null }])
  expect(sql.all("SELECT role FROM obj_member_names WHERE id = 'mb_z'")).toEqual([{ role: "ended" }])
})

test("a second revocation overtaking the directory retry refuses the review", async () => {
  const { hub, deps, members, create, request, approve, code, sql } = await reviewHub()
  members.push({ id: "y", name: "Y", role: "member", since: 3 }, { id: "z", name: "Z", role: "member", since: 4 })
  const round = await request((await create()).id, "mb_n")
  let reads = 0
  deps.objDirectory = () => {
    if (++reads === 1) return members
    if (reads === 2) queueMicrotask(() => hub.revoke({ actorId: "y" }))
    return members.slice(0, 3)
  }
  const vote = code(approve(round))
  hub.revoke({ actorId: "z" })
  expect(await vote).toBe("unavailable")
  expect(reads).toBe(2)
  expect(sql.all("SELECT decision FROM obj_reviews")).toEqual([{ decision: null }])
})

test("a rolled-back revocation leaves the pending directory read in charge", async () => {
  const { hub, deps, members, m, db, sql, link } = await reviewHub()
  await link("laptop", "n")
  db.run("CREATE TRIGGER fail_revoke BEFORE DELETE ON machines BEGIN SELECT RAISE(ABORT, 'rollback'); END")
  const pending = Promise.withResolvers<typeof members>()
  let reads = 0
  deps.objDirectory = () => {
    reads++
    return pending.promise
  }
  const first = hub.objBootstrap(m)
  expect(() => hub.revoke({ actorId: "n" })).toThrow("rollback")
  const second = hub.objBootstrap(m)
  pending.resolve([{ ...members[0]!, name: "New" }, members[1]!])
  for (const result of await Promise.all([first, second])) expect(result).toMatchObject({ member: { name: "New" } })
  expect(reads).toBe(1)
  expect(sql.all("SELECT role FROM obj_member_names WHERE id = 'mb_n'")).toEqual([{ role: "member" }])
})

test("a directory outage still lets the alarm expire idle machines and re-arm", async () => {
  const { hub, deps, clock, connect, ok, sql } = await reviewHub()
  const socket = connect("grant", "m")
  await ok(socket, "hello", { protocol: PROTOCOL, machine: "desk", claim: { handle: "lead" } })
  socket.close()
  hub.closed(socket)
  clock.now += HUB_LIMITS.clientMachineIdleS * 1000
  let reads = 0
  deps.objDirectory = () => {
    reads++
    throw new Error("offline")
  }
  const next = await hub.alarm(async () => true)
  expect(reads).toBe(1)
  expect(sql.all("SELECT name FROM machines")).toEqual([])
  expect(next).toBeGreaterThan(clock.now)
  expect(next).toBe(hub.nextAlarm())
})

test("a shared directory timeout releases callers and lets the alarm expire machines and re-arm", async () => {
  const { hub, deps, clock, connect, ok, sql, link, members, m, code, asM } = await reviewHub()
  const socket = connect("grant", "m")
  await ok(socket, "hello", { protocol: PROTOCOL, machine: "desk", claim: { handle: "lead" } })
  socket.close()
  hub.closed(socket)
  const bridge = await link("laptop", "n")
  bridge.close()
  hub.closed(bridge)
  deps.machineWake = async () => ({ ok: true })
  sql.all("INSERT INTO machine_wakes (machine, next, fails, retry_at) VALUES ('laptop', 0, 0, ?)", clock.now)
  clock.now += HUB_LIMITS.clientMachineIdleS * 1000
  deps.objDirectoryTimeoutMs = 10
  let reads = 0
  deps.objDirectory = () => {
    reads++
    return new Promise<never>(() => {})
  }
  const [next, dashboard, spaces] = await Promise.all([hub.alarm(async () => true), code(hub.objBootstrap(m)), code(asM("obj_spaces"))])
  expect([dashboard, spaces]).toEqual(["unavailable", "unavailable"])
  expect(reads).toBe(1)
  expect(sql.all("SELECT name FROM machines")).toEqual([{ name: "laptop" }])
  expect(sql.all("SELECT machine FROM machine_wakes WHERE retry_at > ?", clock.now)).toEqual([{ machine: "laptop" }])
  expect(next).toBeGreaterThan(clock.now)
  expect(next).toBe(hub.nextAlarm())
  deps.objDirectory = () => [{ ...members[0]!, name: "New" }, members[1]!]
  expect(await hub.objBootstrap(m)).toMatchObject({ member: { name: "New" } })
}, 1000)

test("a timed-out directory read holds publication until recovery and cannot overwrite it", async () => {
  const { hub, deps, members, m, code, sql, frames, request, create } = await reviewHub()
  await request((await create()).id, "mb_n")
  frames.length = 0
  const late = Promise.withResolvers<typeof members>()
  deps.objDirectoryTimeoutMs = 10
  deps.objDirectory = () => late.promise
  expect(await code(hub.objBootstrap(m))).toBe("unavailable")
  hub.revoke({ actorId: "n" })
  expect(frames).toEqual([])
  deps.objDirectory = () => [{ ...members[0]!, name: "New" }]
  expect(await hub.objBootstrap(m)).toMatchObject({ member: { name: "New" } })
  expect(frames.map((f) => (f.frame.event as any).actor)).toEqual(["system"])
  late.resolve(members)
  await Bun.sleep(0)
  expect(sql.all("SELECT name, role FROM obj_member_names ORDER BY id")).toEqual([
    { name: "New", role: "owner" },
    { name: "N", role: "ended" },
  ])
}, 1000)

test("plain inbox, message and subscribe need no directory even on a hub with objectives", async () => {
  const { deps, connect, ok, link } = await reviewHub()
  const x = await link("x", "m")
  const y = connect("client", "n")
  await ok(y, "hello", { protocol: PROTOCOL, machine: "desk", claim: { handle: "lead" } })
  const { id } = await ok(x, "forward", { from: "impl", params: { to: "desk/lead", body: "plain" } })
  x.conn.subscribed = false
  const back = await ok(y, "send", { to: "x/impl", body: "back" })
  let reads = 0
  deps.objDirectory = () => {
    reads++
    throw new Error("offline")
  }
  expect((await ok(y, "inbox")).messages).toMatchObject([{ id }])
  expect((await ok(y, "message", { id })).message.id).toBe(id)
  expect((await ok(x, "subscribe")).replayed).toBe(1)
  expect(x.pushes("deliver").at(-1).message.id).toBe(back.id)
  expect(reads).toBe(0)
})

test("mirror reconciles a replacement during a directory outage but holds publication until recovery", async () => {
  const { deps, ok, link, create, request, frames, members, asM } = await reviewHub()
  const z = await link("z", "n")
  const mirror = (incarnation: string) => ok(z, "mirror", { endpoints: [{ ...rootView("impl"), incarnation }] })
  await mirror("old.0")
  const item = await create()
  await request(item.id, "ada/z/impl")
  frames.length = 0
  deps.objDirectory = () => Promise.reject(new Error("offline"))
  await mirror("new.0")
  expect(frames).toEqual([])
  deps.objDirectory = () => members
  expect((await asM("obj_reviews", { item: item.id })).reviews[0].dismissal).toBe("ineligible")
  expect(frames.map((f) => (f.frame.event as any).actor)).toEqual(["system"])
})

test("hub directory failure and truncation never erase the last membership", async () => {
  const { deps, create, request, members, asM } = await reviewHub()
  const { id } = await create()
  await request(id, "mb_n")
  for (const read of [() => Promise.reject(new Error("offline")), () => Array(10_000).fill(members[0])]) {
    deps.objDirectory = read
    await expect(asM("obj_reviews", { item: id })).rejects.toMatchObject({ code: "unavailable" })
  }
  deps.objDirectory = () => members
  expect((await asM("obj_reviews", { item: id })).reviews[0].state).toBe("requested")
})

for (const removed of ["space", "org"]) {
  test(`B2/B3 hub review revocation from the ${removed} blocks replay, frames, inbox and wake for just that reader`, async () => {
    const { request, create, link, ok, rpc, asM, n, call, code, decide, frames, members, hub, deps, sql } = await reviewHub("private")
    const z = await link("z", "n")
    for (const principal of ["mb_n", "ada/z/impl"]) await asM("obj_space_member", { space: "work", principal, role: "member" })
    const { id } = await create()
    const hidden = await create({ space: (await asM("obj_space_create", { slug: "secret", key: "S" })).id })
    await asM("obj_put", { type: "relation", relation: "related", item: id, to: hidden.id })
    const relation = frames.find((entry) => (entry.frame.event as any)?.type === "related" && (entry.frame.event as any).item === id)!
    const reader = { member: "mb_m", role: "owner" }
    expect(JSON.stringify(relation.render!(reader))).toContain(hidden.id)
    expect(JSON.stringify(relation.render!(n))).toContain('"hidden":true')
    const r = await request(id, "mb_n", { request_note: "read only here" })
    const vote = decide(r, { comment: "private verdict", client_id: "vote" })
    await call(n, "obj_review_decide", vote)
    await ok(z, "mirror", { endpoints: [{ ...rootView("impl"), presence: "hibernated", wake: "hook:claude-bg" }] })
    const assignment = await request(id, "ada/z/impl", { request_note: "never in a frame" })
    const pending = z.pushes("deliver").find((d) => d.message.obj?.seq === assignment.request_seq)
    expect(pending).toBeDefined()
    z.frames.length = 0
    frames.length = 0
    if (removed === "org") members.pop()
    else for (const principal of ["ada/z/impl", "mb_n"]) await asM("obj_space_member", { space: "work", principal, remove: true })
    const history = await asM("obj_reviews", { item: id })
    expect(history.reviews[0].dismissal).toBe("ineligible")
    expect(history.reviews[1].comment).toBe("private verdict")
    expect(await code(call(n, "obj_review_decide", vote))).toBe("not_found")
    for (const method of ["obj_get", "obj_reviews", "obj_context"]) expect(await code(call(n, method, { item: id }))).toBe("not_found")
    const denied = await rpc(z, "obj_forward", { from: "impl", method: "obj_reviews", params: { item: id } })
    expect(denied.error.data.code).toBe("not_found")
    const inbox = await call(n, "obj_inbox").catch((e) => e.code)
    expect(JSON.stringify(inbox)).not.toContain(id)
    expect(frames.some((f) => f.sees(reader))).toBe(true)
    expect(frames.some((f) => f.sees({ ...n, role: "admin" }))).toBe(false)
    expect(JSON.stringify(frames)).not.toContain("private verdict")
    expect(sql.all("SELECT principal FROM obj_notifs WHERE principal = ? AND item = ? AND seq > ?", assignment.reviewer, id, assignment.request_seq)).toEqual(
      [],
    )
    await ok(z, "subscribe", { after: 0 })
    expect(z.pushes("deliver")).toEqual([])
    // biome-ignore-start lint/complexity/useLiteralKeys: replay the same deferred delivery after revocation
    let wakes = 0
    deps.machineWake = async () => {
      wakes++
      return { ok: true, status: 200 }
    }
    hub["waiters"].set(assignment.reviewer, new Set([() => wakes++]))
    z.conn.subscribed = false
    hub["route"](pending.seq, assignment.reviewer)
    // biome-ignore-end lint/complexity/useLiteralKeys: deferred delivery
    expect(wakes).toBe(0)
  })
}

const adoptionHello = { protocol: PROTOCOL, machine: "desk", bridge: true, topics: true, objectives: true }
const adoptionPaths = ["hello", "disconnect", "first mirror after leave", "hello after restart"] as const

function objectiveMailDrops(sql: Sql) {
  return sql
    .all<{ endpoint: string; detail: string }>("SELECT endpoint, detail FROM audit WHERE event = 'objectives_mail_dropped'")
    .map(({ endpoint, detail }) => ({ endpoint, ...JSON.parse(detail) }))
}

async function queuedObjectiveMail() {
  const f = await reviewHub("private")
  const { connect, ok, asM, create, n, call, code } = f
  const direct = connect("grant", "m", { role: "owner" })
  const { endpoint } = await ok(direct, "hello", { protocol: PROTOCOL, machine: "desk", claim: { handle: "lead" } })
  const agent = "ada/desk/lead"
  await asM("obj_space_member", { space: "work", principal: agent, role: "member" })
  const item = await create({ agent, title: "Private assignment" })
  const ask = await asM("obj_ask", { item: item.id, text: "Private question" })
  expect(ask.message).toBeString()
  const { messages } = await ok(direct, "inbox")
  expect(messages).toMatchObject([
    { kind: "status", obj: { type: "assigned", item: item.id } },
    { kind: "request", id: ask.message, obj: { type: "asked", item: item.id } },
  ])
  expect(await code(call(n, "obj_get", { item: item.id }))).toBe("not_found")
  return { ...f, direct, endpoint: endpoint.id, agent, item, messages }
}

test("objectives adoption after grant revocation starts with no queued objectives mail", async () => {
  const { hub, direct, ok, rpc, connect, sql, endpoint } = await queuedObjectiveMail()
  direct.close()
  hub.closed(direct)
  const next = connect("next", "n", { role: "member" })
  expect((await rpc(next, "hello", adoptionHello)).error.data.code).toBe("unauthorized")
  const queued = () => sql.all("SELECT seq FROM deliveries WHERE endpoint = ?", endpoint)
  expect(queued()).toHaveLength(2)
  hub.revoke({ tokenId: "grant" })
  expect(queued()).toEqual([])
  expect(objectiveMailDrops(sql)).toEqual([{ endpoint, deliveries: 2, reason: "reclaim" }])
  expect((await rpc(next, "hello", adoptionHello)).error.data.code).toBe("unauthorized")
  const replacement = connect("fresh", "m", { role: "owner" })
  await ok(replacement, "hello", adoptionHello)
  expect((await ok(replacement, "subscribe")).replayed).toBe(0)
  expect(objectiveMailDrops(sql)).toHaveLength(1)
})

for (const member of ["same", "unknown"]) {
  test(`a direct re-claim keeps objectives mail for the ${member} member on an unchanged binding`, async () => {
    const { hub, direct, sql, endpoint, connect, ok, messages } = await queuedObjectiveMail()
    direct.close()
    hub.closed(direct)
    if (member === "unknown") sql.all("UPDATE endpoints SET obj_controller = NULL WHERE id = ?", endpoint)
    const next = connect("grant", "m", { role: "owner" })
    const claimed = await ok(next, "hello", { protocol: PROTOCOL, machine: "desk", claim: { handle: "lead" } })
    expect(claimed.endpoint.id).toBe(endpoint)
    expect((await ok(next, "inbox")).messages).toEqual(messages)
    expect(objectiveMailDrops(sql)).toEqual([])
    expect(sql.all("SELECT obj_controller FROM endpoints WHERE id = ?", endpoint)).toEqual([{ obj_controller: "mb_m" }])
  })
}

test("ending membership audits objectives mail before revoking the member's bindings", async () => {
  const { hub, sql, endpoint } = await queuedObjectiveMail()
  hub.revoke({ actorId: "m" })
  expect(sql.all("SELECT seq FROM deliveries WHERE endpoint = ?", endpoint)).toEqual([])
  expect(objectiveMailDrops(sql)).toEqual([{ endpoint, deliveries: 2, reason: "member_ended" }])
})

async function adoptObjectiveMail(path: (typeof adoptionPaths)[number], controller: "m" | "n", removeAgent = false) {
  const f = await queuedObjectiveMail()
  const { hub, direct, connect, ok, sql, asM, agent, endpoint } = f
  const disconnect = () => {
    direct.close()
    hub.closed(direct)
  }
  if (path === "first mirror after leave") await ok(direct, "leave")
  if (path !== "disconnect") disconnect()
  if (removeAgent) await asM("obj_space_member", { space: "work", principal: agent, remove: true })
  // Isolate adoption with mail still queued. A normal binding change purges it first.
  if (controller === "n") sql.all("UPDATE machines SET actor_id = 'n', token_id = 'next' WHERE name = 'desk'")
  if (path === "hello after restart") {
    hub.reset()
    hub.init({ user: "ada" })
  }
  const bridge = controller === "m" ? connect("grant", "m", { role: "owner" }) : connect("next", "n", { role: "member" })
  await ok(bridge, "hello", adoptionHello)
  if (path === "disconnect") {
    expect((await ok(bridge, "subscribe")).replayed).toBe(0)
    disconnect()
  }
  await ok(bridge, "mirror", { endpoints: [{ ...rootView("lead"), presence: "hibernated", wake: "hook:cli" }] })
  expect(sql.all("SELECT id, obj_controller, auth FROM endpoints WHERE remote = 'desk/lead'")).toEqual([
    { id: endpoint, obj_controller: `mb_${controller}`, auth: "account+bridge" },
  ])
  if (path !== "disconnect") await ok(bridge, "subscribe", { after: 0 })
  return { ...f, bridge }
}

for (const path of adoptionPaths) {
  test(`objectives adoption on ${path} delivers the assignment and ask once for the same controller`, async () => {
    const { bridge, ok, messages, sql } = await adoptObjectiveMail(path, "m")
    const delivered = bridge.pushes("deliver")
    expect(delivered.map((d) => [d.endpoint, d.message.id])).toEqual(messages.map((m: any) => ["desk/lead", m.id]))
    if (path !== "first mirror after leave") expect(delivered[0].seq).toBeGreaterThan(messages.at(-1).seq)
    expect(await ok(bridge, "ack", { seqs: delivered.map((d) => d.seq) })).toEqual({ acked: 2 })
    expect((await ok(bridge, "subscribe", { after: 0 })).replayed).toBe(0)
    expect(bridge.pushes("deliver")).toHaveLength(2)
    expect(objectiveMailDrops(sql)).toEqual([])
  })

  test(`objectives adoption on ${path} with a different controller withholds private mail and wake`, async () => {
    const { bridge, ok, rpc, connect, hub, deps, frames, n, m, item, sql, clock, messages, endpoint, call } = await adoptObjectiveMail(path, "n")
    const events = frames.filter((f) => (f.frame.event as any)?.item === item.id)
    expect(events.some((f) => f.sees(m))).toBe(true)
    expect(events.some((f) => f.sees(n))).toBe(false)
    expect(await call(n, "obj_inbox")).toMatchObject({ notifications: [], unread: 0 })
    for (const method of ["inbox", "message"]) expect((await rpc(bridge, method, { id: messages[0].id })).error.data.code).toBe("method_not_found")

    // Exercise the client read filters in isolation. A bridged machine refuses new direct claims.
    const reader = connect("next", "n", { role: "member" })
    Object.assign(reader.conn, { role: "client", machine: "desk", endpoint, grantBinding: bridge.conn.grantBinding })
    const inbox = (await ok(reader, "inbox")).messages
    const reads = await Promise.all(messages.map(async ({ id }: any) => (await ok(reader, "message", { id })).message?.kind ?? null))
    const wakes: string[] = []
    deps.machineWake = async (event) => {
      wakes.push(event.message.kind)
      return { ok: true }
    }
    bridge.conn.subscribed = false
    sql.all("INSERT INTO machine_wakes (machine, next, fails, retry_at) VALUES ('desk', 0, 0, ?)", clock.now)
    await hub.alarm(async () => true)
    expect({
      delivered: bridge.pushes("deliver").map((d) => d.message.kind),
      inbox: inbox.map((message: any) => message.kind),
      reads,
      wakes,
    }).toEqual({ delivered: [], inbox: [], reads: [null, null], wakes: [] })
    expect(objectiveMailDrops(sql)).toEqual([{ endpoint, deliveries: 2, reason: "adoption" }])
  })
}

test("objectives adoption checks the original controller when the first mirror renames a released claim", async () => {
  const { hub, direct, sql, endpoint, connect, ok } = await queuedObjectiveMail()
  await ok(direct, "leave")
  direct.close()
  hub.closed(direct)
  sql.all("UPDATE machines SET actor_id = 'n', token_id = 'next' WHERE name = 'desk'")
  const bridge = connect("next", "n", { role: "member" })
  await ok(bridge, "hello", adoptionHello)
  await ok(bridge, "mirror", { endpoints: [{ ...rootView("renamed"), was: "lead" }] })
  expect(sql.all("SELECT id FROM endpoints WHERE remote = 'desk/renamed'")).toEqual([{ id: endpoint }])
  expect((await ok(bridge, "subscribe")).replayed).toBe(0)
  expect(objectiveMailDrops(sql)).toEqual([{ endpoint, deliveries: 2, reason: "adoption" }])
})

test("objectives adoption after upgrade does not restore or audit previously deleted mail", async () => {
  const { hub, direct, sql, endpoint, connect, ok, asM, item } = await queuedObjectiveMail()
  direct.close()
  hub.closed(direct)
  // Persist the state after bridge hello and before the first mirror.
  sql.all("UPDATE machines SET kind = 'bridge', topics = 1, objectives = 1 WHERE name = 'desk'")
  sql.all("UPDATE endpoints SET token_hash = NULL WHERE id = ?", endpoint)
  expect(sql.all("DELETE FROM deliveries WHERE endpoint = ? RETURNING seq", endpoint)).toHaveLength(2)
  hub.reset()
  hub.init({ user: "ada" })
  const bridge = connect("grant", "m", { role: "owner" })
  await ok(bridge, "hello", adoptionHello)
  expect(sql.all("SELECT seq FROM deliveries WHERE endpoint = ?", endpoint)).toEqual([])
  const fresh = await asM("obj_ask", { item: item.id, text: "After upgrade" })
  expect(fresh.message).toBeString()
  await ok(bridge, "mirror", { endpoints: [rootView("lead")] })
  expect((await ok(bridge, "subscribe", { after: 0 })).replayed).toBe(1)
  expect(bridge.pushes("deliver").map((d) => d.message.id)).toEqual([fresh.message])
  expect(objectiveMailDrops(sql)).toEqual([])
})

for (const member of ["known", "unknown"]) {
  test(`objectives adoption without a machine binding drops mail for a ${member} claim member`, async () => {
    const { hub, direct, sql, endpoint } = await queuedObjectiveMail()
    direct.close()
    hub.closed(direct)
    if (member === "unknown") sql.all("UPDATE endpoints SET obj_controller = NULL WHERE id = ?", endpoint)
    sql.all("DELETE FROM machines WHERE name = 'desk'")
    // biome-ignore lint/complexity/useLiteralKeys: exercise adoption without a machine binding
    expect(hub["relay"].adoptClaimed("desk")).toEqual([])
    expect(sql.all("SELECT seq FROM deliveries WHERE endpoint = ?", endpoint)).toEqual([])
    expect(objectiveMailDrops(sql)).toEqual([{ endpoint, deliveries: 2, reason: "adoption" }])
  })
}

test("objectives adoption counts drops separately for each endpoint in one hello", async () => {
  const { hub, direct, sql, endpoint, connect, ok, asM, create } = await queuedObjectiveMail()
  direct.close()
  hub.closed(direct)
  for (const handle of ["other", "kept"]) {
    const socket = connect("grant", "m", { role: "owner" })
    await ok(socket, "hello", { protocol: PROTOCOL, machine: "desk", claim: { handle } })
    const agent = `ada/desk/${handle}`
    await asM("obj_space_member", { space: "work", principal: agent, role: "member" })
    await create({ agent })
    socket.close()
    hub.closed(socket)
  }
  sql.all("UPDATE endpoints SET obj_controller = 'mb_n' WHERE id = ?", endpoint)
  const [other] = sql.all<{ id: string }>("UPDATE endpoints SET obj_controller = 'mb_n' WHERE remote = 'desk/other' RETURNING id")
  sql.all("UPDATE endpoints SET obj_controller = NULL WHERE remote = 'desk/kept'")
  const bridge = connect("grant", "m", { role: "owner" })
  await ok(bridge, "hello", adoptionHello)
  await ok(bridge, "subscribe")
  expect(bridge.pushes("deliver").map((d) => d.endpoint)).toEqual(["desk/kept"])
  expect(objectiveMailDrops(sql).sort((a, b) => a.deliveries - b.deliveries)).toEqual([
    { endpoint: other!.id, deliveries: 1, reason: "adoption" },
    { endpoint, deliveries: 2, reason: "adoption" },
  ])
})

test("objectives adoption rolls back the deletion when its audit write fails", async () => {
  const { hub, direct, sql, endpoint, connect, rpc, ok } = await queuedObjectiveMail()
  direct.close()
  hub.closed(direct)
  sql.all("UPDATE machines SET actor_id = 'n', token_id = 'next' WHERE name = 'desk'")
  const bridge = connect("next", "n", { role: "member" })
  failOnce(sql, "INSERT INTO audit", "objectives_mail_dropped")
  expect((await rpc(bridge, "hello", adoptionHello)).error).toBeDefined()
  expect(sql.all("SELECT seq FROM deliveries WHERE endpoint = ?", endpoint)).toHaveLength(2)
  expect(objectiveMailDrops(sql)).toEqual([])
  await ok(bridge, "hello", adoptionHello)
  expect(sql.all("SELECT seq FROM deliveries WHERE endpoint = ?", endpoint)).toEqual([])
  expect(objectiveMailDrops(sql)).toEqual([{ endpoint, deliveries: 2, reason: "adoption" }])
})

test("objectives adoption rechecks the agent's space membership on replay, route and queued wake", async () => {
  const { bridge, hub, deps, endpoint, ok, messages, sql, clock, asM, agent } = await adoptObjectiveMail("hello", "m", true)
  expect(bridge.pushes("deliver")).toEqual([])
  expect(await ok(bridge, "obj_forward", { from: "lead", method: "obj_inbox", params: {} })).toMatchObject({ notifications: [], unread: 0 })
  const wakes: string[] = []
  deps.machineWake = async (event) => {
    wakes.push(event.message.id)
    return { ok: true }
  }
  bridge.conn.subscribed = false
  // biome-ignore-start lint/complexity/useLiteralKeys: offer queued deliveries again before the alarm
  hub["waiters"].set(endpoint, new Set([() => wakes.push("waiter")]))
  for (const delivery of hub["relay"].pending("desk", 0)) hub["route"](delivery.seq, endpoint)
  // biome-ignore-end lint/complexity/useLiteralKeys: deferred delivery
  sql.all("INSERT INTO machine_wakes (machine, next, fails, retry_at) VALUES ('desk', 0, 0, ?)", clock.now)
  await hub.alarm(async () => true)
  expect(wakes).toEqual([])
  await asM("obj_space_member", { space: "work", principal: agent, role: "member" })
  await ok(bridge, "subscribe", { after: 0 })
  expect(bridge.pushes("deliver").map((d) => d.message.id)).toEqual(messages.map((m: any) => m.id))
})

test("P16 dashboard and direct human calls record members, never the shared inbox", async () => {
  const { connect, create, ok, sql, deny, request, members } = await reviewHub()
  members.push({ id: "t", name: "T", role: "member", since: 3 })
  const human = connect("direct", "n", { role: "member" })
  await ok(human, "hello", { protocol: PROTOCOL, machine: "desk", human: true, tty: true })
  const dashboard = await create()
  const direct = await ok(human, "obj_create", { space: "work", title: "Work", kind: "issue" })
  for (const [item, id] of [
    [dashboard, "mb_m"],
    [direct, "mb_n"],
  ]) {
    expect(item.creator).toBe(id)
    expect(sql.all("SELECT review_contributors FROM obj_items WHERE id = ?", item.id)).toEqual([{ review_contributors: JSON.stringify([id]) }])
    await deny(item.id, id)
    await request(item.id, "mb_t")
  }
})

test("P16 old direct rows need an authenticated claim, even with a machine binder", async () => {
  for (const auth of ["account", "account+bridge", "local-uid"]) {
    const { connect, ok, sql, create, request, deny, members, hub } = await reviewHub()
    members.push({ id: "t", name: "T", role: "member", since: 3 })
    const direct = connect("direct", "n")
    const { endpoint } = await ok(direct, "hello", { protocol: PROTOCOL, machine: "desk", claim: { handle: "lead" } })
    sql.all("UPDATE endpoints SET auth = ?, obj_controller = NULL WHERE id = ?", auth, endpoint.id)
    const item = await ok(direct, "obj_create", { space: "work", title: "Work", kind: "issue" })
    expect(sql.all("SELECT review_contributors FROM obj_items WHERE id = ?", item.id)).toEqual([{ review_contributors: '["mb_n"]' }])
    await deny(item.id, "mb_n")
    await request(item.id, "mb_t")
    await deny((await create()).id, endpoint.id)
    hub.closed(direct)
    const assigned = await create({ agent: endpoint.id })
    expect(sql.all("SELECT review_contributors FROM obj_items WHERE id = ?", assigned.id)).toEqual([{ review_contributors: '["mb_m","!unknown-controller"]' }])
  }
})

test("P16 a mirror tombstone supplies missing proof but never invents a personal owner", async () => {
  for (const actor of ["n", "0", null]) {
    const { link, create, sql, hub, members, request, deny } = await reviewHub()
    members.push({ id: "t", name: "T", role: "member", since: 3 })
    await link("desk", "n")
    const item = await create({ agent: "ada/desk/impl" })
    hub.revoke({ tokenId: "desk" })
    sql.all("UPDATE endpoints SET obj_controller = NULL WHERE id = ?", item.agent)
    sql.all("UPDATE machine_tombstones SET actor_id = ? WHERE name = 'desk'", actor)
    sql.all("UPDATE obj_items SET review_contributors = '[]' WHERE id = ?", item.id)
    if (actor === "n") await deny(item.id, "mb_n")
    await request(item.id, "mb_t")
    const ids = actor === "n" ? ["mb_m", "mb_n"] : ["mb_m"]
    expect(sql.all("SELECT review_contributors FROM obj_items WHERE id = ?", item.id)).toEqual([{ review_contributors: JSON.stringify(ids) }])
  }
})

test("P16 forgetting a mirror tombstone keeps the binder excluded through release to the parent", async () => {
  const { link, create, ok, sql, hub, members, request, deny } = await reviewHub()
  members.push({ id: "t", name: "T", role: "member", since: 3 })
  await link("base", "m")
  const desk = await link("desk", "n")
  await ok(desk, "mirror", { endpoints: [rootView("impl", "base/impl")] })
  const item = await create({ agent: "ada/desk/impl" })
  const [parent] = sql.all<{ id: string }>("SELECT id FROM endpoints WHERE remote = 'base/impl'")
  hub.revoke({ tokenId: "desk" })
  expect(sql.all("UPDATE machine_tombstones SET at = 0 WHERE name = 'desk' RETURNING actor_id")).toEqual([{ actor_id: "n" }])
  sql.all("UPDATE endpoints SET obj_controller = NULL WHERE id = ?", item.agent)
  sql.all("UPDATE obj_items SET review_contributors = ? WHERE id = ?", '["mb_m"]', item.id)
  await hub.alarm(async () => true)
  expect(sql.all("SELECT name FROM machine_tombstones WHERE name = 'desk'")).toEqual([])
  expect(sql.all("SELECT agent, last_agent, review_contributors FROM obj_items WHERE id = ?", item.id)).toEqual([
    { agent: parent!.id, last_agent: item.agent, review_contributors: '["mb_m","mb_n"]' },
  ])
  await deny(item.id, "mb_n")
  expect((await request(item.id, "mb_t")).state).toBe("requested")
  // biome-ignore lint/complexity/useLiteralKeys: compare the two identity lookups on the retired row
  const host = hub["relay"]["objHost"]()
  expect(host.contributionController!(item.agent)).toBe("mb_n")
  expect(host.controller!(item.agent)).toBeNull()
  expect(host.verifiedRoot!(item.agent)).toBe(false)
  await deny((await create()).id, item.agent)
})

test("P16 a foreign proxy is historical evidence only and cannot be assigned or review", async () => {
  const { link, create, request, asM, sql } = await reviewHub()
  await link("desk", "n")
  const item = await create()
  const [proxy] = sql.all<{ id: string }>("UPDATE endpoints SET remote = '@other/desk/impl', auth = 'contact' WHERE remote = 'desk/impl' RETURNING id")
  sql.all("UPDATE obj_items SET last_agent = ? WHERE id = ?", proxy!.id, item.id)
  await expect(asM("obj_update", { item: item.id, set: { agent: proxy!.id } })).rejects.toMatchObject({ code: "not_found" })
  await expect(request(item.id, proxy!.id)).rejects.toMatchObject({ code: "not_found" })
  await request(item.id, "mb_n")
  expect(sql.all("SELECT review_contributors FROM obj_items WHERE id = ?", item.id)).toEqual([{ review_contributors: '["mb_m","foreign:other"]' }])
})

test("P16 missing members and system references do not contribute on a legacy request", async () => {
  const { create, request, sql } = await reviewHub()
  const item = await create()
  sql.all("UPDATE obj_items SET creator = 'mb_missing', last_agent = 'system' WHERE id = ?", item.id)
  await request(item.id, "mb_n")
  expect(sql.all("SELECT review_contributors FROM obj_items WHERE id = ?", item.id)).toEqual([{ review_contributors: '["mb_m"]' }])
})

test("a direct claim records its new controller and precedes its binding in the audit log", async () => {
  const { connect, rpc, ok, sql } = await reviewHub()
  const socket = connect("grant", "n")
  const hello = { protocol: PROTOCOL, machine: "desk" }
  expect((await rpc(socket, "hello", { ...hello, claim: { handle: "/" } })).error.data.code).toBe("invalid_params")
  expect(sql.all("SELECT name FROM machines")).toEqual([])
  await ok(socket, "hello", { ...hello, claim: { handle: "lead" } })
  expect(sql.all("SELECT obj_controller FROM endpoints WHERE remote = 'desk/lead'")).toEqual([{ obj_controller: "mb_n" }])
  expect(sql.all("SELECT event FROM audit WHERE event IN ('claim', 'machine_bind') ORDER BY id")).toEqual([{ event: "claim" }, { event: "machine_bind" }])
})

test("hub review direct grant survives disconnect and becomes ineligible on leave", async () => {
  const { connect, create, hub, ok, request, asM } = await reviewHub()
  const s = connect("grant", "n", { scoped: true })
  const hello = { protocol: PROTOCOL, machine: "direct" }
  const { token } = await ok(s, "hello", { ...hello, claim: { handle: "lead" } })
  const item = await create()
  const round = await request(item.id, "ada/direct/lead")
  hub.closed(s)
  expect((await asM("obj_reviews", { item: item.id })).reviews[0].state).toBe("requested")
  const resumed = connect("grant", "n", { scoped: true })
  await ok(resumed, "hello", { ...hello, resume: token })
  await ok(resumed, "obj_review_decide", { item: item.id, review: round.id, decision: "approved" })
  await ok(resumed, "leave")
  expect((await asM("obj_reviews", { item: item.id })).reviews[0].dismissal).toBe("ineligible")
})

test("hub review membership, dismissal and outbox roll back together", async () => {
  const { create, request, asM, members, db, sql, frames, hub } = await reviewHub()
  const item = await create()
  await request(item.id, "mb_n")
  frames.length = 0
  db.run("CREATE TRIGGER fail_member BEFORE UPDATE ON obj_member_names WHEN NEW.since = 3 BEGIN SELECT RAISE(ABORT, 'no'); END")
  members[1]!.since = 3
  await expect(asM("obj_reviews", { item: item.id })).rejects.toMatchObject({ code: "unavailable" })
  hub.objFlush()
  expect(frames).toEqual([])
  expect(sql.all("SELECT state FROM obj_reviews")).toEqual([{ state: "requested" }])
  expect(sql.all("SELECT role, since FROM obj_member_names WHERE id = 'mb_n'")).toEqual([{ role: "member", since: 2 }])
  db.run("DROP TRIGGER fail_member")
  expect((await asM("obj_reviews", { item: item.id })).reviews[0].dismissal).toBe("ineligible")
  expect(frames.map((f) => (f.frame.event as any).actor)).toEqual(["system"])
})

const guardError = "review required: this store needs an engine with review support"
const legacy = {
  close: "UPDATE obj_items SET state = 'done', state_cat = 'completed', version = version + 1 WHERE id = ?",
  insert: `INSERT INTO obj_items (id, space, number, kind, title, body, state, state_cat, priority, prio_rank, creator, path, depth, rank, created_at, updated_at, version)
    SELECT 'old-' || id, space, 101, kind, title, body, 'done', 'completed', priority, prio_rank, creator, path, depth, rank, created_at, updated_at, 1
    FROM obj_items WHERE id = ?`,
  settings: "UPDATE obj_spaces SET settings = '{}' WHERE id = (SELECT space FROM obj_items WHERE id = ?)",
}

for (const [action, write] of Object.entries(legacy)) {
  test(`hub review guards roll back a legacy ${action} write`, async () => {
    const { sql, db, create } = await reviewHub()
    const parent = await create()
    const child = await create({ parent: parent.id })
    const snapshot = () => ["obj_items", "obj_spaces", "obj_reviews", "obj_events"].map((table) => sql.all(`SELECT * FROM ${table} ORDER BY id`))
    const before = snapshot()
    expect(
      db.transaction(() => {
        db.run("UPDATE obj_spaces SET seq = seq + 1, next_number = next_number + 1")
        db.run("UPDATE obj_items SET r_completed = r_completed + 1, p_completed = p_completed + 1 WHERE id = ?", parent.id)
        db.run("INSERT INTO obj_events (space, seq, id, at, actor, type, summary) SELECT id, seq, 'old', 1, created_by, 'updated', 'old' FROM obj_spaces")
        db.run(write, child.id)
      }),
    ).toThrow(guardError)
    expect(snapshot()).toEqual(before)
  })
}

test("hub review guards enforce the exact item and version even for approved canceled or archived work", async () => {
  const { db, sql, create, request, approve, asM } = await reviewHub()
  const item = await create()
  const pending = await request(item.id, "mb_n")
  const close = () => db.run(legacy.close, item.id)
  expect(close).toThrow(guardError)
  await approve(pending)
  const other = await create()
  expect(() => db.run(legacy.close, other.id)).toThrow(guardError)
  for (const change of ["state_cat = 'canceled'", "archived_at = 1"]) {
    expect(
      db.transaction(() => {
        db.run(`UPDATE obj_items SET ${change} WHERE id = ?`, item.id)
        close()
      }),
    ).toThrow(guardError)
  }
  expect((await asM("obj_update", { item: item.id, set: { state: "done" } })).state).toBe("done")
  const reopened = await asM("obj_update", { item: item.id, set: { state: "todo" } })
  expect(close).toThrow(guardError)
  db.run("UPDATE obj_reviews SET used_version = ?", reopened.version + 1)
  close()
  expect(sql.all("SELECT state FROM obj_items WHERE id = ?", item.id)).toEqual([{ state: "done" }])
  await approve(await request(other.id, "mb_n"))
  db.run(legacy.close, other.id)
})

test("hub review guards follow stored mode, malformed settings and audited re-enablement", async () => {
  const { db, create, asM } = await reviewHub()
  const item = await create()
  const other = await asM("obj_space_create", { slug: "plain", key: "P" })
  const plain = await create({ space: other.id })
  db.run("UPDATE obj_spaces SET settings = '{bad' WHERE id = ?", other.id)
  for (const write of Object.values(legacy)) db.run(write, plain.id)
  for (const value of ["{bad", '{"review":null}', '{"review":[]}', "{}"])
    expect(() => db.run("UPDATE obj_spaces SET settings = ? WHERE slug = 'work'", [value])).toThrow(guardError)
  const policy = (review: unknown) => asM("obj_space_update", { space: "work", set: { settings: { review } }, reason: "Update" })
  await policy({ mode: "none" })
  db.run(legacy.close, item.id)
  await policy(required)
  const open = await create()
  for (const write of Object.values(legacy)) expect(() => db.run(write, open.id)).toThrow(guardError)
  db.run(legacy.close, item.id)
})

test("hub review guards commit with the policy and marker, then repair on reopen", async () => {
  const { db, member, call, sql, deps } = setup()
  const m = member("m", "owner")
  const guards = () => sql.all("SELECT name FROM sqlite_schema WHERE type = 'trigger' AND name GLOB 'obj_review_guard_v1_*'")
  const enable = () => call(m, "obj_space_create", { slug: "work", key: "W", settings: { review: required } })
  db.run("CREATE TRIGGER fail_event BEFORE INSERT ON obj_events BEGIN SELECT RAISE(ABORT, 'no'); END")
  await expect(enable()).rejects.toMatchObject({ code: "unavailable" })
  expect(guards()).toEqual([])
  expect(sql.all("SELECT 1 FROM obj_review_policy WHERE space = ''")).toEqual([])
  db.run("DROP TRIGGER fail_event")
  await enable()
  expect(guards()).toHaveLength(3)
  for (const row of guards()) db.run(`DROP TRIGGER ${row.name}`)
  const reopen = () => new RelayHub(deps).init({ user: "ada" })
  reopen()
  expect(guards()).toHaveLength(3)
  db.run("DROP TRIGGER obj_review_guard_v1_settings")
  db.run("CREATE TRIGGER obj_review_guard_v1_settings BEFORE UPDATE ON obj_spaces BEGIN SELECT 1; END")
  reopen()
  const version = sql.all("PRAGMA schema_version")
  reopen()
  expect(sql.all("PRAGMA schema_version")).toEqual(version)
  expect(() => db.run("UPDATE obj_spaces SET settings = '{}'")).toThrow(guardError)
})

test("a failed SQLite probe leaves existing guards untouched and a marked hub read-only", async () => {
  const { deps, db, sql, create, m } = await reviewHub()
  const { id } = await create()
  db.run("DROP TRIGGER obj_review_guard_v1_insert")
  db.run("CREATE TRIGGER obj_review_guard_v1_insert BEFORE INSERT ON obj_items BEGIN SELECT RAISE(ABORT, 'older guard'); END")
  db.run("DROP TRIGGER obj_review_guard_v1_settings")
  const guards = () => sql.all("SELECT name, sql FROM sqlite_master WHERE type = 'trigger' ORDER BY name")
  const before = guards()
  const logged: string[] = []
  const reopened = new RelayHub({ ...deps, reviews: false, log: (event) => logged.push(event) })
  reopened.init({ user: "ada" })
  expect(logged).toContain("relay_obj_review_guards_unavailable")
  expect(guards()).toEqual(before)
  expect((await reopened.objBootstrap(m)).capabilities).not.toContain("objectives.reviews")
  const rpc = (method: string, params: object) => reopened.objRpc(m, { jsonrpc: "2.0", id: 1, method, params })
  expect(await rpc("obj_get", { item: id })).toMatchObject({ result: { id } })
  expect(await rpc("obj_update", { item: id, set: { title: "edit" } })).toMatchObject({ error: { data: { code: "unavailable" } } })
  expect(() => db.run(legacy.close, id)).toThrow(guardError)
  expect(guards()).toEqual(before)
})

test("hub review rechecks the grant and mirrored holder after waiting for the directory", async () => {
  const { deps, link, create, request, rpc, ok, decide, members, asM } = await reviewHub()
  const z = await link("z", "n")
  await ok(z, "mirror", { endpoints: [{ ...rootView("impl"), incarnation: "old.0" }] })
  const item = await create()
  const r = await request(item.id, "ada/z/impl")
  const pause = Promise.withResolvers<typeof members>()
  deps.objDirectory = () => pause.promise
  const vote = rpc(z, "obj_forward", { from: "impl", method: "obj_review_decide", params: decide(r) })
  deps.objDirectory = () => members
  await ok(z, "mirror", { endpoints: [{ ...rootView("impl"), incarnation: "next.0" }] })
  pause.resolve(members)
  expect((await vote).error.data.code).toBe("unauthorized")
  expect((await asM("obj_reviews", { item: item.id })).reviews[0]).toMatchObject({ decision: null, dismissal: "ineligible" })
})

test("hub review retirement releases the worker and keeps its last proven controller for older items", async () => {
  const { link, create, asM, deny, ok, connect, sql, request } = await reviewHub()
  await link("z", "n")
  const item = await create({ agent: "ada/z/impl" })
  const other = await create()
  await request(other.id, "ada/z/impl")
  const owner = connect("owner", "m", { role: "owner" })
  await ok(owner, "hello", { protocol: PROTOCOL, observe: true })
  await ok(owner, "machines_rm", { name: "z" })
  expect((await asM("obj_get", { item: item.id })).agent).toBeNull()
  expect((await asM("obj_reviews", { item: other.id })).reviews[0].dismissal).toBe("ineligible")
  sql.all("UPDATE obj_items SET review_contributors = '[]' WHERE id = ?", item.id)
  await deny(item.id, "mb_n")
})

test("hub review observes role loss, stale credentials and a subsequent restoration", async () => {
  const { n, members, call, asM, create, request } = await reviewHub("private")
  members[1]!.role = "admin"
  const item = await create()
  await request(item.id, "mb_n")
  members[1]!.role = "member"
  await expect(call({ ...n, role: "admin" }, "obj_get", { item: item.id })).rejects.toMatchObject({ code: "not_found" })
  members[1]!.role = "admin"
  expect((await asM("obj_reviews", { item: item.id })).reviews[0].dismissal).toBe("ineligible")
})

test("hub review refuses a null org actor and accepts a proven personal owner", async () => {
  const { connect, ok, rpc, sql } = setup()
  const hello = { protocol: PROTOCOL, machine: "desk", bridge: true, objectives: true }
  expect((await rpc(connect("bad", null, { role: "member" }), "hello", hello)).error.data.code).toBe("unauthorized")
  const personal = connect("personal", null)
  expect((await ok(personal, "hello", hello)).capabilities).toContain("objectives.reviews")
  await ok(personal, "mirror", { endpoints: [{ address: "local/", kind: "human" }, rootView("lead")] })
  const forward = (from: string, method: string, params: unknown) => ok(personal, "obj_forward", { from, method, params })
  await forward("", "obj_space_create", { slug: "work", key: "W", access: "org_write", settings: { review: required } })
  await forward("lead", "obj_create", { space: "work", kind: "issue", title: "Work" })
  expect(sql.all("SELECT review_contributors FROM obj_items")).toEqual([{ review_contributors: '["mb_0"]' }])
})
