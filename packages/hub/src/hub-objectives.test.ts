// biome-ignore-all lint/suspicious/noExplicitAny: JSON-RPC results and frames are untyped wire data
import { Database } from "bun:sqlite"
import { expect, test } from "bun:test"
import { FakeJudgeClient, PROTOCOL, type Sql, type SqlValue } from "@scp-dev/core"
import { HUB_LIMITS, type HubConn, type HubGrant, type HubSocket, RelayHub } from "./hub"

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

function setup() {
  const db = new Database(":memory:")
  const sql: Sql = { all: <T>(q: string, ...p: SqlValue[]) => db.query(q).all(...p) as T[] }
  const live = new Set<FakeSocket>()
  const frames: { frame: Record<string, unknown>; sees: (m: { member: string; role: string | null }) => boolean }[] = []
  const clock = { now: START }
  const hub = new RelayHub({
    sql,
    hash: (v) => new Bun.CryptoHasher("sha256").update(v).digest("hex"),
    transaction: (fn) => db.transaction(fn)(),
    now: () => clock.now,
    sockets: () => [...live],
    save: () => {},
    limits: { ...HUB_LIMITS, machines: 16, endpoints: 512, sockets: 64 },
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
  const boot = hub.objBootstrap(member("bo")) as any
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
