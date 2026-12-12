// biome-ignore-all lint/suspicious/noExplicitAny: JSON-RPC results and frames are untyped wire data
import { Database } from "bun:sqlite"
import { expect, setSystemTime, test } from "bun:test"
import { FakeJudgeClient, PROTOCOL, type Sql, type SqlValue } from "@scp-dev/core"
import { HUB_LIMITS, type HubConn, type HubDeps, type HubGrant, type HubSocket, RelayHub } from "./hub"

const START = 1_800_000_000_000

class FakeSocket implements HubSocket {
  frames: any[] = []
  constructor(
    public conn: HubConn,
    private readonly live: Set<FakeSocket>,
  ) {}
  send(text: string): void {
    this.frames.push(JSON.parse(text))
  }
  close(): void {
    this.live.delete(this)
  }
  pushes(method: string): any[] {
    return this.frames.filter((f) => f.id === undefined && f.method === method).map((f) => f.params)
  }
}

function setup(limits: Partial<Record<keyof typeof HUB_LIMITS, number>> = {}, objDirectory?: HubDeps["objDirectory"], transactional = true) {
  const db = new Database(":memory:")
  const sql: Sql = { all: <T>(q: string, ...p: SqlValue[]) => db.query(q).all(...p) as T[] }
  const live = new Set<FakeSocket>()
  const frames: { frame: Record<string, unknown>; sees: (m: { member: string; role: string | null }) => boolean }[] = []
  const clock = { now: START }
  const hub = new RelayHub({
    sql,
    hash: (v) => new Bun.CryptoHasher("sha256").update(v).digest("hex"),
    ...(transactional ? { transaction: <T>(fn: () => T) => db.transaction(fn)() } : {}),
    now: () => clock.now,
    sockets: () => [...live],
    save: () => {},
    limits: { ...HUB_LIMITS, machines: 16, endpoints: 512, sockets: 64, ...limits },
    ...(objDirectory ? { objDirectory } : {}),
    objDashboard: (frame, sees) => frames.push({ frame, sees }),
  })
  hub.init({ user: "ada" })
  let id = 1
  const connect = (tokenId: string, actorId: string | null, extra: Partial<HubGrant> = {}) => {
    const s = new FakeSocket(
      RelayHub.connection({ tokenId, userId: "usr_1", actorId, expiresAt: START + 3_600_000, scoped: false, role: null, ...extra }),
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
  const bridge = async (machine: string, objectives: boolean, tokenId: string, actorId: string) => {
    const s = connect(tokenId, actorId)
    await ok(s, "hello", { protocol: PROTOCOL, machine, bridge: true, topics: true, objectives })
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
    if (r.error) throw Object.assign(new Error(r.error.message), { code: r.error.data?.code })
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
  return { hub, ok, rpc, connect, bridge, member, call, code, frames, clock, db }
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

test("a retried ask through the hub returns its first result and sends once", async () => {
  const { bridge, member, call } = setup()
  const laptop = await bridge("laptop", true, "tok_l", "ana")
  const owner = member("ana", "owner")
  await call(owner, "obj_space_create", { slug: "scp", key: "SCP" })
  await call(owner, "obj_space_member", { space: "scp", principal: "ada/laptop/impl", role: "member" })
  const item = await call(owner, "obj_create", { space: "ada/scp", kind: "issue", title: "decide", agent: "ada/laptop/impl" })
  const first = await call(owner, "obj_ask", { item: item.id, text: "A or B?", client_id: "ask-1" })
  const again = await call(owner, "obj_ask", { item: item.id, text: "A or B?", client_id: "ask-1" })
  expect(first.message).toEqual(expect.any(String))
  expect(again).toEqual(first)
  expect(laptop.pushes("deliver").filter((d) => d.message.body?.text?.includes("A or B?")).length).toBe(1)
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

test("a held chat turn whose hold expires unreviewed is taken back, as a refused one is", async () => {
  const { hub, bridge, member, call, db, clock } = setup()
  const judge = new FakeJudgeClient([JSON.stringify({ verdict: "hold", categories: ["private"], reason: "test", redactions: [] })])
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
  db.query("UPDATE endpoints SET harness_session = 's1' WHERE id = ?").run(item.agent)
  const chat = await call(owner, "obj_chat_start", { item: item.id })
  db.query("UPDATE obj_chats SET state = 'ready', endpoint_id = ? WHERE id = ?").run(item.agent, chat.id)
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
