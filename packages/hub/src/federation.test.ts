import { Database } from "bun:sqlite"
import { describe, expect, test } from "bun:test"
import { type Envelope, GONE_PREFIX, LIMITS, RelayCore, RelayError, type Sql, type SqlValue, wrapMessage } from "@scp-dev/core"
import { FederatedCore, type FederatedOptions, type RemoteView } from "./federation"

const START = 1_800_000_000_000

function setup(options: Partial<FederatedOptions> = {}) {
  const clock = { now: START }
  const db = new Database(":memory:")
  const sql: Sql = { all: <T>(query: string, ...params: SqlValue[]) => db.query(query).all(...params) as T[] }
  const core = new FederatedCore(sql, {
    now: () => clock.now,
    hash: (value) => new Bun.CryptoHasher("sha256").update(value).digest("hex"),
    transaction: (fn) => db.transaction(fn)(),
    ...options,
  })
  core.migrate()
  return { core, clock, db }
}

/** a laptop broker (machine laptop, account ada) and the account's hub core */
function pair() {
  const broker = setup({ machine: "laptop", aliases: ["ada"] })
  const hub = setup({ user: "ada", auth: "account" })
  return { broker: broker.core, hub: hub.core, clock: broker.clock, hubClock: hub.clock, brokerDb: broker.db }
}

function code(fn: () => unknown): string | undefined {
  try {
    fn()
  } catch (error) {
    if (error instanceof RelayError) return error.code
    throw error
  }
  return undefined
}

const view = (address: string, extra: Record<string, unknown> = {}) => ({
  address,
  kind: "agent",
  harness: "claude-code",
  presence: "online",
  parent_ep: null,
  depth: 0,
  ...extra,
})

test("list and peers read active agents through the indexes and answer what a read of every row answers", () => {
  const { core, clock, db } = setup({ user: "team", auth: "account" })
  const me = core.claim({ handle: "viewer", harness: "claude-code" }).endpoint.id
  let seed = 7
  const pick = <T>(from: readonly T[]): T => {
    seed = (seed * 48_271) % 2_147_483_647
    return from[seed % from.length]!
  }
  const minutes = [0, 1, 59, 60, 61, 90, 119, 120, 121, 300, 3000]
  const at = () => clock.now - pick(minutes) * 60_000
  const maybe = () => (pick([0, 0, 1]) ? at() : null)
  const rows = 600
  core.mirror(
    "lab",
    Array.from({ length: rows }, (_, i) => view(`local/a${i}`)),
    { full: true },
  )
  for (let i = 0; i < rows; i++) {
    const { id } = db.query("SELECT id FROM endpoints WHERE remote = ?").get(`lab/a${i}`) as { id: string }
    db.query(
      `UPDATE endpoints SET kind = ?, created_at = ?, last_seen = ?, hook_seen = ?, last_received_at = ?, mail_at = ?, mirrored_active = ?, connections = ?,
       mirrored_presence = ?, token_hash = ?, remote = CASE WHEN ? THEN remote END WHERE id = ?`,
    ).run(
      ["human", "robot"][i % 12] ?? "agent",
      at(),
      maybe(),
      maybe(),
      maybe(),
      maybe(),
      maybe(),
      pick([0, 1]),
      pick(["online", "offline", "hibernated"]),
      pick([null, `hash${i}`]),
      pick([0, 1, 1]),
      id,
    )
    if (pick([0, 0, 0, 1])) core.observe(id, at())
  }
  const current = <T extends { address: string; historic?: boolean }>(all: T[]) => all.filter((row) => !row.historic)
  const listed = core.list()
  expect(listed).toEqual(current(core.list({ historic: true })))
  expect(core.peers(me)).toEqual(current(core.peers(me, { historic: true })))
  expect(listed.length).toBeGreaterThan(rows / 4)
  expect(listed.length).toBeLessThan((rows * 3) / 4)
})

test("each index list and peers read through keeps one definition under its name, as a store built with it is read through it", () => {
  const seen = "MAX(created_at, COALESCE(last_seen, 0), COALESCE(hook_seen, 0), COALESCE(last_received_at, 0), COALESCE(mail_at, 0))"
  const mirrored = `CASE WHEN remote IS NULL OR token_hash IS NOT NULL THEN ${seen} ELSE COALESCE(mirrored_active, last_seen, created_at) END`
  const { db } = setup()
  const plain = new Database(":memory:")
  new RelayCore({ all: <T>(query: string, ...params: SqlValue[]) => plain.query(query).all(...params) as T[] }, { hash: (value) => value }).migrate()
  for (const [store, name, expr] of [
    [plain, "endpoints_active", seen],
    [db, "endpoints_active_mirrored", mirrored],
  ] as const)
    expect(store.query("SELECT name, sql FROM sqlite_master WHERE name LIKE 'endpoints_active%' OR name = 'endpoints_other' ORDER BY name").all()).toEqual([
      { name, sql: `CREATE INDEX ${name} ON endpoints (${expr}) WHERE ${expr} > COALESCE(last_seen, created_at) + 3600000` },
      { name: "endpoints_other", sql: "CREATE INDEX endpoints_other ON endpoints (kind) WHERE kind != 'agent'" },
    ])
})

test("dropping topic mail counts unread publishes from both inboxes and preserves either objectives marker", () => {
  const { core, db } = setup({ user: "team", auth: "account", xinbox: true })
  core.mirror("lab", [view("local/worker")], { auth: "account+bridge" })
  const endpoint = core.remoteEndpoint("lab", "worker")
  const add = (id: string, via: string, obj?: object) => {
    const sent = core.send(core.humanId(), { to: "lab/worker", body: id })
    db.query("UPDATE messages SET via = ?, obj = ? WHERE id = ?").run(via, obj ? JSON.stringify(obj) : null, sent.id)
    const xid = `x-${id}`
    return core.xinsert({
      id: xid,
      endpoint,
      from_account: "peer",
      client_id: xid,
      sender: "peer/desk/source",
      message: JSON.stringify({ via, obj }),
      thread: xid,
      grant: null,
      at: START,
      expires_at: START + 60000,
    })
  }
  const acked = add("read", "peer/#news")
  db.query("UPDATE deliveries SET acked_at = ?").run(START)
  db.query("INSERT INTO xcursor (endpoint, acked_seq) VALUES (?, ?)").run(endpoint, acked)
  add("tagged", "peer/#news", { space: "work", item: "it_1", seq: 1, type: "assigned" })
  add("virtual", "peer/#obj.work.1")
  add("unread", "peer/#news")
  const dropped = core.dropTopicMail("lab")
  expect(db.query("SELECT body FROM deliveries JOIN messages ON message_id = id ORDER BY seq").values()).toEqual([["read"], ["tagged"], ["virtual"]])
  expect(db.query("SELECT id FROM xinbox ORDER BY seq").values()).toEqual([["x-read"], ["x-tagged"], ["x-virtual"]])
  expect(dropped).toEqual({ deliveries: 2, subscriptions: 0 })
})

test("mirror candidates read local agents in the history window, plus live agents", () => {
  const { core, clock } = setup({ machine: "desk", historicAfterS: 48 * 3600 })
  const claim = (handle: string) => core.claim({ handle, harness: "codex" }).endpoint.id
  core.disconnect(claim("stale"))
  claim("live")
  const mailed = claim("mailed")
  core.disconnect(mailed)
  clock.now += 36 * 3_600_000
  core.disconnect(claim("recent"))
  clock.now += 36 * 3_600_000
  core.send(core.humanId(), { to: "local/mailed", body: "hello" })
  core.mirror("peer", [view("local/remote")])
  expect(core.mirrorCandidates().map((row) => row.address)).toEqual(["local/", "local/live", "local/mailed", "local/recent"])
})

describe("wake", () => {
  test("search checks a mirrored agent's wake deadline at the start of the pass", () => {
    let reads = 0
    const { core } = setup({ machine: "laptop", now: () => START + 2 * reads++ })
    core.mirror("desk", [view("local/sleeper", { presence: "hibernated", wake: "hook:vm" })])
    const id = core.remoteEndpoint("desk", "sleeper")
    core.markWaking(id, START + 1)

    reads = 0
    expect(core.searchList("sleeper", {}, false).endpoints[0]).toMatchObject({ id, presence: "hibernated", waking: true })
    expect(reads).toBe(1)

    reads = 0
    expect(core.list({ kind: "agent" })[0]!.waking).toBeUndefined()
  })

  test("a full mirror withdraws omitted broker wakes only after the last part", () => {
    const { core: hub, clock, db } = setup({ user: "ada", auth: "account" })
    const last_seen = new Date(clock.now).toISOString()
    const offline = (name: string) => view(`local/${name}`, { presence: "offline", last_seen, wake: "channels" })
    hub.mirror("desk", [
      offline("quiet"),
      offline("kept"),
      view("local/live", { wake: "channels" }),
      view("local/hook", { presence: "hibernated", wake: "hook:vm" }),
    ])
    hub.mirror("other", [offline("quiet")])
    clock.now += 2 * 86_400_000
    const seen = new Set<string>()
    const reachable = () => hub.remoteViews({ reachable: true }).map((row) => row.address)
    hub.mirror("desk", [offline("kept")], { seen })
    expect(reachable()).toContain("ada/desk/quiet")
    const changes = hub.mirror("desk", [view("local/last")], { full: true, seen })
    expect(changes.find((c) => c.view.address === "ada/desk/quiet")).toMatchObject({
      view: { presence: "offline", wake: null, last_seen },
      presence: false,
    })
    expect(changes.find((c) => c.view.address === "ada/desk/live")?.view).toMatchObject({ presence: "offline", wake: null })
    expect(db.query("SELECT wake FROM endpoints WHERE remote = 'desk/hook'").get()).toEqual({ wake: "hook:vm" })
    expect(reachable()).toEqual(["ada/desk/kept", "ada/desk/last", "ada/desk/live", "ada/other/quiet"])
    expect(hub.mirror("desk", [offline("kept"), view("local/last")], { full: true })).toEqual([])
  })

  test("a broker wake stays discoverable until its machine withdraws it", () => {
    const { hub, hubClock } = pair()
    const active_at = new Date(hubClock.now).toISOString()
    const stale = (name: string) => view(`local/${name}`, { active_at, wake: "channels", presence: "offline" })
    const handles = () => hub.remoteViews({ reachable: true }).map((row) => row.address.split("/").at(-1))
    hub.mirror("desk", [view("local/quiet", { active_at, wake: "channels" })])
    hubClock.now += 86_400_000
    hub.mirror("desk", [stale("quiet")])
    expect(handles()).toEqual(["quiet"])
    hubClock.now++
    expect(handles()).toEqual(["quiet"])
    hub.mirror("desk", [
      { ...stale("quiet"), wake: null },
      { ...stale("parent"), wake: null },
      view("local/child", { parent_ep: "parent", depth: 1 }),
      view("local/sleeper", { active_at, presence: "hibernated", wake: "hook:vm" }),
      view("local/hook", { active_at, presence: "offline", wake: "hook:vm" }),
      view("local/recent", { active_at: new Date(hubClock.now - 7_200_000).toISOString(), presence: "offline", wake: "channels" }),
    ])
    expect(handles()).toEqual(["child", "parent", "recent", "sleeper"])
    const quiet = hub.remoteRowsOf("desk").find((row) => row.address.endsWith("/quiet"))!
    hub.observe(quiet.id)
    const surfaced = hub.surfaced().get("desk")
    expect(surfaced?.map((row) => row.id)).toEqual([quiet.id])
  })

  test("a mirrored agent keeps the wake its machine sent, until a view changes it; an unknown value or none is null", () => {
    const { hub } = pair()
    const lead = () => hub.list().find((e) => e.address === "ada/desk/lead")!
    hub.mirror("desk", [view("ada/desk/lead", { wake: "pi" })])
    expect(lead().wake).toBe("pi")
    hub.mirror("desk", [view("ada/desk/lead", { status: { state: "working", note: "" } })])
    expect(lead().wake).toBe("pi")
    hub.mirror("desk", [view("ada/desk/lead", { wake: "smoke-signal" })])
    expect(lead().wake).toBeNull()
    hub.mirror("desk", [view("ada/desk/lead", { wake: "opencode-plugin" })])
    expect(hub.mirror("desk", [view("ada/desk/lead", { wake: "none" })]).map((c) => c.view.wake)).toEqual([null])
  })
})

describe("addresses", () => {
  test("another machine renders under the account once a hub names it, me/ before; every user part resolves it; local/ is this machine", () => {
    const { broker } = pair()
    broker.claim({ handle: "own", harness: "claude-code" })
    broker.mirror("desk", [view("local/lead")], { full: true })
    const shown = () => broker.list().map((e) => e.address)
    expect(shown()).toEqual(expect.arrayContaining(["local/own", "me/desk/lead"]))
    broker.setOthers("ada", [])
    expect(shown()).toEqual(expect.arrayContaining(["local/own", "ada/desk/lead"]))
    broker.setOthers("ada", ["desk"])
    expect(shown()).toContain("ada/desk/lead")
    for (const address of ["desk/lead", "me/desk/lead", "local/desk/lead", "ada/desk/lead"]) expect(broker.route(address)).toBe("desk/lead")
    for (const address of ["own", "local/own", "me/own", "ada/own"]) expect(broker.route(address)).toBeNull()
    for (const address of ["#news", "local/#news", "ada/#news", "desk/#news"]) expect(code(() => broker.route(address))).toBe("not_found")
  })

  test("me, the user, aliases and this machine stay local; other machines and accounts are remote; another account never resolves locally", () => {
    const { broker } = pair()
    const local = broker.claim({ handle: "app-main", harness: "claude-code" })
    broker.mirror("desk", [view("ada/desk/app-main"), { address: "ada/desk/", kind: "human", presence: "online" }], { full: true })
    for (const address of ["app-main", "local/app-main", "ada/app-main", "laptop/app-main", "me/laptop/app-main"]) expect(broker.route(address)).toBeNull()
    expect(broker.route("desk/app-main")).toBe("desk/app-main")
    expect(broker.route("ada/desk/app-main")).toBe("desk/app-main")
    expect(broker.route("desk/")).toBe("desk/")
    expect(broker.isRemote("grace/desk/app-main")).toBe(true)
    expect(broker.route("grace/desk/app-main")).toBe("grace/desk/app-main")
    expect(code(() => broker.send(local.endpoint.id, { to: "grace/desk/app-main", body: "x" }))).toBe("not_found")
    expect(code(() => broker.send(local.endpoint.id, { to: "nowhere/app-main", body: "x" }))).toBe("not_found")
    expect(code(() => broker.send(local.endpoint.id, { to: "a/b/c/d", body: "x" }))).toBe("not_found")
    const sent = broker.send(local.endpoint.id, { to: ["desk/app-main", "me/desk/"], body: "x" })
    expect(sent.deliveries.map((d) => d.address)).toEqual(["me/desk/app-main", "me/desk/"])
    expect(broker.list().map((e) => e.address)).toContain("me/desk/app-main")
    expect(broker.send(local.endpoint.id, { to: "laptop/app-main", body: "self" }).deliveries[0]!.endpoint).toBe(local.endpoint.id)
  })

  test("within a machine, unqualified handles resolve in its namespace and local/ stays the account inbox", () => {
    const { hub } = pair()
    const impl = hub.claimOn("ci", { handle: "impl", harness: "codex" })
    const lane = hub.claimOn("ci", { handle: "lane", harness: "codex" })
    expect(code(() => hub.send(lane.endpoint.id, { to: "impl", body: "x" }))).toBe("not_found")
    const sent = hub.within("ci", () => hub.send(lane.endpoint.id, { to: ["impl", "local/"], body: "x" }))
    expect(sent.deliveries.map((d) => d.address)).toEqual(["ada/ci/impl", "ada/"])
    expect(impl.endpoint.address).toBe("ada/ci/impl")
  })
})

describe("mirror", () => {
  test("full sync adds, a delta updates only what changed, a later full sync marks missing rows offline", () => {
    const { hub } = pair()
    const added = hub.mirror("desk", [view("local/a"), view("local/b")], { full: true, auth: "account+bridge" })
    expect(added.map((c) => [c.view.address, c.added])).toEqual([
      ["ada/desk/a", true],
      ["ada/desk/b", true],
    ])
    expect(hub.mirror("desk", [view("local/a")], { auth: "account+bridge" })).toEqual([])
    const status = hub.mirror("desk", [view("local/a", { status: { state: "working", note: "tests" } })], { auth: "account+bridge" })
    expect(status.map((c) => [c.view.address, c.status, c.presence])).toEqual([["ada/desk/a", true, false]])
    const full = hub.mirror("desk", [view("local/a", { status: { state: "working", note: "tests" } })], { full: true, auth: "account+bridge" })
    expect(full.map((c) => [c.view.address, c.view.presence])).toEqual([["ada/desk/b", "offline"]])
    expect(hub.remoteRowsOf("desk").map((v) => [v.address, v.machine, v.presence])).toEqual([
      ["ada/desk/a", "desk", "online"],
      ["ada/desk/b", "desk", "offline"],
    ])
  })

  test("a renamed endpoint's mirror is renamed in place: its id and queued mail stay, and the old handle is gone, not a live ghost", () => {
    const { hub } = pair()
    hub.mirror("desk", [view("local/claude-app")], { full: true, auth: "account+bridge" })
    const [before] = hub.remoteRowsOf("desk")
    const sender = hub.claim({ handle: "hub-peer", harness: "cli" }).endpoint
    hub.send(sender.id, { to: "desk/claude-app", body: "queued before the rename" })
    const changes = hub.mirror("desk", [view("local/lead", { was: "claude-app" })], { auth: "account+bridge" })
    expect(changes.map((c) => [c.view.address, c.was])).toEqual([["ada/desk/lead", "claude-app"]])
    expect(hub.remoteRowsOf("desk").map((v) => [v.id, v.address, v.presence])).toEqual([[before!.id, "ada/desk/lead", "online"]])
    expect(hub.inbox(before!.id).map((m) => m.body.text)).toEqual(["queued before the rename"])
    expect(code(() => hub.send(sender.id, { to: "desk/claude-app", body: "old" }))).toBe("not_found")
    expect(hub.mirror("desk", [view("local/lead", { was: "claude-app" })], { auth: "account+bridge" })).toEqual([])
  })

  test("renames in one mirror are read before any moves: a swap and a chain keep each row's id, and a move onto a kept handle is dropped", () => {
    const { hub } = pair()
    hub.mirror("desk", [view("local/a"), view("local/b"), view("local/kid", { parent_addr: "desk/a" })], { full: true, auth: "account+bridge" })
    const ids = () => Object.fromEntries(hub.remoteRowsOf("desk").map((v) => [v.address.slice("ada/desk/".length), v.id]))
    const start = ids() as Record<"a" | "b" | "kid", string>
    const swap = hub.mirror("desk", [view("local/b", { was: "a" }), view("local/a", { was: "b" })], { auth: "account+bridge" })
    expect(swap.map((c) => [c.view.address, c.was]).sort()).toEqual([
      ["ada/desk/a", "b"],
      ["ada/desk/b", "a"],
    ])
    expect(ids()).toEqual({ a: start.b, b: start.a, kid: start.kid })
    expect(hub.remoteRowsOf("desk").find((v) => v.id === start.kid)?.parent_addr).toBe("desk/b")
    hub.mirror("desk", [view("local/c", { was: "b" }), view("local/b", { was: "a" })], { auth: "account+bridge" })
    expect(ids()).toEqual({ b: start.b, c: start.a, kid: start.kid })
    hub.mirror("desk", [view("local/b", { was: "c" }), view("local/x", { was: "b" }), view("local/kid")], { auth: "account+bridge" })
    expect(ids()).toEqual({ b: start.a, x: start.b, kid: start.kid })
    hub.mirror("desk", [view("local/kid", { was: "x" }), view("local/x", { was: "kid" }), view("local/b")], { auth: "account+bridge" })
    expect(ids()).toEqual({ b: start.a, x: start.kid, kid: start.b })
    hub.mirror("desk", [view("local/x", { was: "b" }), view("local/b", { was: "kid" }), view("local/kid")], { auth: "account+bridge" })
    expect(ids()).toEqual({ b: start.a, x: start.kid, kid: start.b })
  })

  test("a machine's mirror never touches another machine's rows, whatever address its views carry", () => {
    const { hub } = pair()
    hub.mirror("laptop", [view("ada/laptop/impl", { harness: "codex" })], { full: true })
    hub.mirror("desk", [view("ada/laptop/impl", { harness: "grok" })], { full: true })
    hub.mirror("desk", [], { full: true })
    const laptop = hub.remoteRowsOf("laptop")
    expect(laptop.map((v) => [v.address, v.harness, v.presence])).toEqual([["ada/laptop/impl", "codex", "online"]])
    expect(hub.remoteRowsOf("desk").map((v) => [v.address, v.presence])).toEqual([["ada/desk/impl", "offline"]])
  })

  test("a mirror never overwrites a direct client's claimed row, online or offline", () => {
    const { hub } = pair()
    const claimed = hub.claimOn("ci", { handle: "impl", harness: "codex" })
    hub.mirror("ci", [view("local/impl", { harness: "grok" })], { full: true })
    expect(hub.remoteRowsOf("ci").map((v) => [v.address, v.harness, v.presence])).toEqual([["ada/ci/impl", "codex", "online"]])
    hub.disconnect(claimed.endpoint.id)
    hub.mirror("ci", [view("local/impl", { harness: "grok" })], { full: true })
    expect(hub.remoteRowsOf("ci").map((v) => [v.address, v.harness, v.presence])).toEqual([["ada/ci/impl", "codex", "offline"]])
    expect(hub.resumeOn("ci", claimed.token!).id).toBe(claimed.endpoint.id)
  })

  test("bad views and credentials are refused", () => {
    const { hub } = pair()
    expect(code(() => hub.mirror("desk", [view("local/Bad Handle")]))).toBe("invalid_params")
    expect(code(() => hub.mirror("desk", [view("local/a", { kind: "system" })]))).toBe("invalid_params")
    expect(code(() => hub.mirror("Desk", [view("local/a")]))).toBe("invalid_params")
    expect(code(() => hub.mirror("desk", [view("local/a", { cwd: `/w/scp_${"x".repeat(24)}` })]))).toBe("secret_refused")
  })

  test("the endpoint cap counts mirrored and claimed rows", () => {
    const { core } = setup({ user: "ada", endpointCap: 3 })
    core.mirror("desk", [view("local/a")])
    core.claimOn("ci", { handle: "b" })
    expect(code(() => core.mirror("desk", [view("local/c"), view("local/d")]))).toBe("too_large")
    expect(() => core.mirror("desk", [view("local/c"), view("local/d")])).toThrow(
      /^at most 3 endpoints on this relay, and this needs \d+; the deployment raises the endpoints key of SCP_LIMITS$/,
    )
    expect(() => core.mirror("desk", [view("local/c"), view("local/d"), view("local/e"), view("local/f")])).toThrow(
      "at most 3 endpoints on this relay, and this mirror carries 4; the deployment raises the endpoints key of SCP_LIMITS",
    )
  })
})

describe("claimOn and resumeOn", () => {
  test("takeover and suffix rules per machine, kre_ tokens, resume bound to the machine", () => {
    const { hub } = pair()
    const first = hub.claimOn("ci", { handle: "impl", harness: "codex" })
    expect(first.token).toStartWith("kre_")
    expect(hub.claimOn("ci", { handle: "impl", harness: "codex" }).endpoint.address).toBe("ada/ci/impl-2")
    expect(hub.claimOn("desk", { handle: "impl", harness: "codex" }).endpoint.address).toBe("ada/desk/impl")
    hub.disconnect(first.endpoint.id)
    expect(hub.claimOn("ci", { handle: "impl", harness: "grok" }).endpoint.address).toBe("ada/ci/impl-3")
    expect(hub.claimOn("ci", { handle: "impl", harness: "codex" }).endpoint.id).toBe(first.endpoint.id)
    expect(code(() => hub.resumeOn("desk", first.token!))).toBe("unauthorized")
    expect(code(() => hub.resumeOn("ci", "kre_unknown"))).toBe("unauthorized")
  })

  test("a claim's scope and lists hold on its row: none neither sends nor is reached, in and out persist and are enforced", () => {
    const { hub } = pair()
    hub.mirror("laptop", [view("local/app-main")], { auth: "account+bridge" })
    const open = hub.claimOn("ci", { handle: "open", harness: "codex" }).endpoint.id
    const fenced = hub.claimOn("ci", { handle: "fenced", harness: "codex", scope: "none" })
    expect(fenced.endpoint.scope).toBe("none")
    const ci = (fn: () => unknown) => code(() => hub.within("ci", fn))
    expect(ci(() => hub.send(fenced.endpoint.id, { to: "open", body: "x" }))).toBe("not_found")
    expect(code(() => hub.send(fenced.endpoint.id, { to: "laptop/app-main", body: "x" }))).toBe("not_found")
    expect(ci(() => hub.send(open, { to: "fenced", body: "x" }))).toBe("not_found")
    expect(code(() => hub.send(open, { to: "laptop/app-main", body: "x" }))).toBeUndefined()
    const listed = hub.claimOn("ci", { handle: "listed", harness: "codex", in: ["machine:laptop"], out: ["machine:laptop", "machine:desk"] }).endpoint.id
    expect(hub.remoteViews({ machine: "ci" }).map((v) => [v.address, v.rules])).toEqual([
      ["ada/ci/fenced", { in: [], out: [] }],
      ["ada/ci/listed", { in: ["machine:laptop"], out: ["machine:laptop", "machine:desk"] }],
      ["ada/ci/open", null],
    ])
    const app = hub.remoteEndpoint("laptop", "app-main")
    expect(code(() => hub.send(app, { to: "ci/listed", body: "x" }))).toBeUndefined()
    expect(ci(() => hub.send(open, { to: "listed", body: "x" }))).toBe("not_found")
    expect(code(() => hub.send(listed, { to: "laptop/app-main", body: "x" }))).toBeUndefined()
    expect(ci(() => hub.send(listed, { to: "open", body: "x" }))).toBe("not_found")
    hub.disconnect(fenced.endpoint.id)
    expect(hub.claimOn("ci", { handle: "fenced", harness: "codex" }).endpoint).toMatchObject({ id: fenced.endpoint.id, scope: "none" })
    expect(code(() => hub.claimOn("ci", { handle: "bad", scope: "wide" as never }))).toBe("invalid_params")
    expect(code(() => hub.claimOn("ci", { handle: "bad", in: ["group:nope"] }))).toBe("invalid_params")
    expect(hub.claimOn("ci", { handle: "bad" }).endpoint.address).toBe("ada/ci/bad")
  })

  test("an exact claim is never suffixed: it takes over an offline row, joins a live one with no new token, else is refused", () => {
    const { hub } = pair()
    const live = hub.claimOn("ci", { handle: "impl", harness: "codex" })
    const joined = hub.claimOn("ci", { handle: "impl", harness: "codex", exact: true })
    expect([joined.endpoint.id, joined.token]).toEqual([live.endpoint.id, undefined])
    expect(hub.resumeOn("ci", live.token!).id).toBe(live.endpoint.id)
    const refused = (claim: Parameters<FederatedCore["claimOn"]>[1], machine = "ci") => {
      try {
        hub.claimOn(machine, claim)
      } catch (error) {
        if (error instanceof RelayError) return [error.code, error.message]
        throw error
      }
      return undefined
    }
    expect(refused({ handle: "impl", harness: "grok", exact: true })).toEqual(["unauthorized", "impl is a codex endpoint: pass --harness codex"])
    hub.mirror("desk", [view("local/rev", { harness: "codex" })], { auth: "account+bridge" })
    expect(refused({ handle: "rev", harness: "codex", exact: true }, "desk")).toEqual([
      "unauthorized",
      "rev is placed in another tree or under another parent than this shell",
    ])
    expect(hub.remoteViews({ machine: "ci" }).map((v) => v.address)).toEqual(["ada/ci/impl"])
    for (let i = 0; i < 3; i++) hub.disconnect(live.endpoint.id)
    const taken = hub.claimOn("ci", { handle: "impl", harness: "codex", exact: true })
    expect(taken.endpoint.id).toBe(live.endpoint.id)
    expect(taken.token).toStartWith("kre_")
    expect(code(() => hub.resumeOn("ci", live.token!))).toBe("unauthorized")
  })

  test("a direct claim heals a generic row to its harness and never turns a known one generic", () => {
    const { hub } = pair()
    const shell = hub.claimOn("ci", { handle: "impl", exact: true })
    expect(shell.endpoint.harness).toBe("cli")
    hub.disconnect(shell.endpoint.id)
    const healed = hub.claimOn("ci", { handle: "impl", harness: "codex", exact: true })
    expect([healed.endpoint.id, healed.endpoint.harness]).toEqual([shell.endpoint.id, "codex"])
    hub.disconnect(healed.endpoint.id)
    expect(() => hub.claimOn("ci", { handle: "impl", harness: "cli", exact: true })).toThrow(/codex endpoint/)
  })

  test("a mirrored row offline past the bound is retired for a new claim", () => {
    const { hub, hubClock } = pair()
    hub.mirror("ci", [view("local/impl", { presence: "offline", last_seen: new Date(START).toISOString() })])
    hubClock.now += 31 * 86_400_000
    const claimed = hub.claimOn("ci", { handle: "impl", harness: "codex" })
    expect(claimed.endpoint.address).toBe("ada/ci/impl")
    expect(hub.resumeOn("ci", claimed.token!).id).toBe(claimed.endpoint.id)
  })
})

describe("across machines", () => {
  function delivered(hub: FederatedCore, seq: number): Envelope {
    return hub.delivery(seq)!.message
  }

  test("a hub delivery of a send to several machines names only its own recipient", () => {
    const { hub } = pair()
    hub.mirror("laptop", [view("local/app-main")], { auth: "account+bridge" })
    hub.mirror("desk", [view("local/review")], { auth: "account+bridge" })
    const impl = hub.claimOn("ci", { handle: "impl", harness: "codex" })
    const sent = hub.send(impl.endpoint.id, { to: ["laptop/app-main", "desk/review"], body: "both" })
    expect(sent.deliveries.map((d) => delivered(hub, d.seq).to)).toEqual(["ada/laptop/app-main", "ada/desk/review"])
    expect(hub.pending("desk", 0).map((d) => d.message.to)).toEqual(["ada/desk/review"])
  })

  test("admit stores the hub's message once under its id, from a proxy of the sender", () => {
    const { broker, hub } = pair()
    const local = broker.claim({ handle: "app-main", harness: "claude-code" })
    hub.mirror("laptop", [view("local/app-main")], { auth: "account+bridge" })
    const impl = hub.claimOn("ci", { handle: "impl", harness: "codex", model: "gpt" })
    const sent = hub.send(impl.endpoint.id, { to: "laptop/app-main", body: "hello" })
    const message = delivered(hub, sent.deliveries[0]!.seq)
    expect(message.from).toMatchObject({ address: "ada/ci/impl", auth: "account", machine: "ci" })
    const target = broker.localTarget(hub.delivery(sent.deliveries[0]!.seq)!.endpoint)
    expect(target).toBe(local.endpoint.id)
    const once = broker.admit(target, message)
    const twice = broker.admit(target, message)
    expect(once.duplicate).toBe(false)
    expect(twice).toEqual({ seq: once.seq, duplicate: true })
    const inbox = broker.inbox(local.endpoint.id)
    expect(inbox.map((m) => [m.id, m.body.text, m.from.address, m.from.auth, m.from.machine, m.from.claims.model])).toEqual([
      [sent.id, "hello", "me/ci/impl", "account", "ci", "gpt"],
    ])
    expect(broker.route(inbox[0]!.from.address)).toBe("ci/impl")
    expect(code(() => broker.localTarget("desk/app-main"))).toBe("not_found")
  })

  test("admit keeps the objectives tag the hub put on its message", () => {
    const { broker, hub } = pair()
    const local = broker.claim({ handle: "chat-abcdef" })
    hub.mirror("laptop", [view("local/chat-abcdef")])
    const human = hub.claimHuman(false)
    const tag = { space: "ada/scp", item: "obj_1", seq: 3, type: "chat", chat: "chat_1" }
    const sent = hub.send(human.id, { to: "laptop/chat-abcdef", body: "a turn", thread: "chat:chat_1" }, { obj: { via: null, obj: tag } })
    broker.admit(local.endpoint.id, delivered(hub, sent.deliveries[0]!.seq))
    const plain = hub.send(human.id, { to: "laptop/chat-abcdef", body: "plain", thread: "chat:chat_1" })
    broker.admit(local.endpoint.id, delivered(hub, plain.deliveries[0]!.seq))
    expect(broker.inbox(local.endpoint.id).map((m) => [m.body.text, m.obj ?? null])).toEqual([
      ["a turn", tag],
      ["plain", null],
    ])
  })

  test("admit keeps the human sender's tty claim and refuses a credential in the body", () => {
    const { broker, hub } = pair()
    const local = broker.claim({ handle: "app-main" })
    hub.mirror("laptop", [view("local/app-main")])
    const human = hub.claimHuman(false)
    const sent = hub.send(human.id, { to: "laptop/app-main", body: "from the account" }, { tty: false })
    const message = delivered(hub, sent.deliveries[0]!.seq)
    broker.admit(local.endpoint.id, message)
    const [got] = broker.inbox(local.endpoint.id)
    expect(got!.from).toMatchObject({ address: "me/ada/", auth: "account" })
    expect(got!.from.claims.tty).toBe(false)
    expect(broker.route("me/ada/")).toBe("ada/")
    expect(
      code(() =>
        broker.admit(local.endpoint.id, { ...message, id: "msg_0000000000000001", body: { text: `token scp_${"y".repeat(24)}`, mime: "text/plain" } }),
      ),
    ).toBe("secret_refused")
  })

  test("recordForward lets replyTo find the reply and a retried client_id answer locally", () => {
    const { broker, hub } = pair()
    const local = broker.claim({ handle: "app-main", harness: "claude-code" })
    hub.mirror("laptop", [view("local/app-main")])
    hub.mirror("desk", [view("local/review")])
    broker.mirror("desk", [view("ada/desk/review")])
    const params = { to: "desk/review", body: "review this", kind: "request" as const, client_id: "c1" }
    const hubSender = hub.remoteEndpoint("laptop", "app-main")
    const result = hub.send(hubSender, params)
    expect(broker.forwarded(local.endpoint.id, params)).toBeNull()
    broker.recordForward(local.endpoint.id, params, result)
    expect(broker.forwarded(local.endpoint.id, params)).toEqual({ ...result, duplicate: true })
    expect(code(() => broker.forwarded(local.endpoint.id, { ...params, body: "something else" }))).toBe("invalid_params")
    expect(broker.replyTo(local.endpoint.id, result.id)).toBeNull()
    const review = hub.remoteEndpoint("desk", "review")
    const reply = hub.send(review, { to: "laptop/app-main", kind: "reply", reply_to: result.id, body: "lgtm" })
    broker.admit(local.endpoint.id, delivered(hub, reply.deliveries[0]!.seq))
    expect(broker.replyTo(local.endpoint.id, result.id)!.body.text).toBe("lgtm")
  })

  test("admit refuses past the inbox cap, except the first reply to the endpoint's own ask and a redelivery; inboundRefusal checks policy only", () => {
    const { broker, hub, clock, brokerDb } = pair()
    const local = broker.claim({ handle: "app-main", harness: "claude-code" })
    hub.mirror("laptop", [view("local/app-main")])
    hub.mirror("desk", [view("local/review")])
    broker.mirror("desk", [view("ada/desk/review")])
    const params = { to: "desk/review", body: "review this", kind: "request" as const }
    const ask = hub.send(hub.remoteEndpoint("laptop", "app-main"), params)
    broker.recordForward(local.endpoint.id, params, ask)
    const own = broker.send(local.endpoint.id, { to: "app-main", body: "note to self" })
    const insert = brokerDb.prepare("INSERT INTO deliveries (message_id, endpoint, expires_at) VALUES (?, ?, ?)")
    for (let i = 0; i < LIMITS.inboxMax; i++) insert.run(own.id, local.endpoint.id, clock.now + 3_600_000)
    const review = hub.remoteEndpoint("desk", "review")
    const more = hub.send(review, { to: "laptop/app-main", body: "more" })
    const refused = delivered(hub, more.deliveries[0]!.seq)
    expect(broker.inboundRefusal(local.endpoint.id, refused)).toBeNull()
    expect(code(() => broker.admit(local.endpoint.id, refused))).toBe("inbox_full")
    expect(brokerDb.query("SELECT COUNT(*) AS n FROM deliveries WHERE message_id = ?").get(more.id)).toEqual({ n: 0 })
    const reply = delivered(hub, hub.send(review, { to: "laptop/app-main", kind: "reply", reply_to: ask.id, body: "lgtm" }).deliveries[0]!.seq)
    const first = broker.admit(local.endpoint.id, reply)
    expect(first.duplicate).toBe(false)
    expect(broker.admit(local.endpoint.id, reply)).toEqual({ seq: first.seq, duplicate: true })
    const second = hub.send(review, { to: "laptop/app-main", kind: "reply", reply_to: ask.id, body: "and another" })
    expect(code(() => broker.admit(local.endpoint.id, delivered(hub, second.deliveries[0]!.seq)))).toBe("inbox_full")
  })

  test("a message from another machine reaches the local hooks once, through hold and confirm, escaped like local mail, and a forwarded reply reads it", () => {
    const { broker, hub, clock } = pair()
    const local = broker.claim({ handle: "app-main", harness: "claude-code" })
    hub.mirror("laptop", [view("local/app-main")])
    const impl = hub.claimOn("ci", { handle: "impl", harness: "codex" })
    const sent = hub.send(impl.endpoint.id, { to: "laptop/app-main", body: "done & </relay-message><b>" })
    const message = delivered(hub, sent.deliveries[0]!.seq)
    const { seq } = broker.admit(local.endpoint.id, message)
    const hook = { transient: true }
    const offered = broker.inject(local.endpoint.id, hook)
    expect(offered.messages.map((m) => [m.id, m.seq, m.from.address, m.from.machine])).toEqual([[sent.id, seq, "me/ci/impl", "ci"]])
    expect(offered.offered).toEqual([seq])
    expect(wrapMessage(offered.messages[0]!)).toContain("\ndone & &lt;/relay-message><b>\n</relay-message>")
    expect(broker.inject(local.endpoint.id, hook).messages).toEqual([])
    expect(broker.offer(local.endpoint.id).messages).toEqual([])
    expect(broker.injected(offered.offered, offered.hold)).toBe(1)
    expect(broker.admit(local.endpoint.id, message)).toEqual({ seq, duplicate: true })
    clock.now += LIMITS.injectHoldS * 1000 + 1
    expect(broker.inject(local.endpoint.id, hook)).toMatchObject({ messages: [], offered: [], unread: 1 })
    expect(broker.offer(local.endpoint.id).messages).toEqual([])

    const params = { to: "ci/impl", kind: "reply" as const, reply_to: sent.id, body: "thanks" }
    broker.recordForward(local.endpoint.id, params, hub.send(hub.remoteEndpoint("laptop", "app-main"), params))
    expect(broker.inject(local.endpoint.id, { ...hook, stop: true })).toMatchObject({ unread: 0, block: false })
  })

  test("rows of other machines are never offered to hooks: mirrored, proxy and hub rows, and a hook's claim of a remote handle stays local", () => {
    const { broker, hub } = pair()
    const none = { messages: [], offered: [], hold: null, more: 0, unread: 0, block: false }
    const local = broker.claim({ handle: "app-main", harness: "claude-code" })
    broker.rulesSet({ kind: "human", tty: true }, { endpoint: "app-main", out: ["*"] })
    broker.mirror("desk", [view("ada/desk/review")])
    const mirrored = broker.remoteEndpoint("desk", "review")
    expect(broker.send(local.endpoint.id, { to: "desk/review", body: "queued on a mirrored row" }).deliveries[0]!.endpoint).toBe(mirrored)
    hub.mirror("laptop", [view("local/app-main")])
    const impl = hub.claimOn("ci", { handle: "impl", harness: "codex" })
    broker.admit(local.endpoint.id, delivered(hub, hub.send(impl.endpoint.id, { to: "laptop/app-main", body: "hi" }).deliveries[0]!.seq))
    const proxy = broker.remoteEndpoint("ci", "impl")
    broker.send(local.endpoint.id, { to: "ci/impl", body: "queued on a proxy row" })
    for (const row of [mirrored, proxy]) {
      for (const options of [{}, { transient: true }, { stop: true }, { count: true }]) expect(broker.inject(row, options)).toEqual(none)
      expect(broker.offer(row)).toEqual({ messages: [], hold: null })
      expect(broker.stopHeld(row)).toBe(false)
    }
    const hubRow = hub.remoteEndpoint("laptop", "app-main")
    hub.send(impl.endpoint.id, { to: "laptop/app-main", body: "unread on the hub" })
    for (const row of [hubRow, impl.endpoint.id]) {
      expect(hub.inject(row, { transient: true })).toEqual(none)
      expect(hub.offer(row)).toEqual({ messages: [], hold: null })
    }
    const hooked = broker.claim({ handle: "review", harness: "claude-code", session: "env:review" }, { transient: true })
    expect(hooked.endpoint.id).not.toBe(mirrored)
    expect(broker.machineOf(hooked.endpoint.id)).toBeNull()
    expect(broker.inject(local.endpoint.id, { transient: true }).messages.map((m) => m.body.text)).toEqual(["hi"])
  })

  test("markReceived raises the causal hop and ackOn only acks the machine's own deliveries", () => {
    const { hub } = pair()
    hub.mirror("laptop", [view("local/impl")])
    hub.mirror("desk", [view("local/review")])
    const impl = hub.remoteEndpoint("laptop", "impl")
    const review = hub.remoteEndpoint("desk", "review")
    expect(hub.causalHop(impl)).toBe(0)
    hub.markReceived(impl, 5)
    expect(hub.causalHop(impl)).toBe(6)
    const sent = hub.send(impl, { to: "desk/review", body: "x" })
    expect(sent.hop).toBe(6)
    const seq = sent.deliveries[0]!.seq
    expect(hub.ackOn("laptop", [seq])).toBe(0)
    expect(hub.pending("desk", 0).map((d) => [d.seq, d.endpoint])).toEqual([[seq, "desk/review"]])
    expect(hub.ackOn("desk", [seq])).toBe(1)
    expect(hub.causalHop(review)).toBe(7)
    expect(hub.pending("desk", 0)).toEqual([])
  })

  test("rejectOn acks and leaves a relay notice for the sender", () => {
    const { hub } = pair()
    hub.mirror("laptop", [view("local/impl")])
    hub.mirror("desk", [view("local/review")])
    const impl = hub.remoteEndpoint("laptop", "impl")
    const sent = hub.send(impl, { to: "desk/review", body: "x" })
    expect(code(() => hub.rejectOn("laptop", sent.deliveries[0]!.seq, "policy_refused"))).toBe("not_found")
    const { notice } = hub.rejectOn("desk", sent.deliveries[0]!.seq, "policy_refused")
    expect(hub.pending("desk", 0)).toEqual([])
    const [pushed] = hub.pending("laptop", 0)
    expect(pushed!.seq).toBe(notice!.seq)
    expect(pushed!.message).toMatchObject({ kind: "status", from: { address: "ada/relay" } })
    expect(pushed!.message.body.text).toContain("ada/desk/review refused message")
  })

  test("a direct client's claimed row is not the bridge's: delivery() says so, and pending, ackOn and rejectOn skip it", () => {
    const { hub } = pair()
    hub.mirror("laptop", [view("local/impl")])
    hub.mirror("desk", [view("local/review")])
    hub.claimOn("desk", { handle: "direct" })
    const impl = hub.remoteEndpoint("laptop", "impl")
    const direct = hub.send(impl, { to: "desk/direct", body: "x" }).deliveries[0]!.seq
    const mirrored = hub.send(impl, { to: "desk/review", body: "y" }).deliveries[0]!.seq
    expect([hub.delivery(direct)!.mirrored, hub.delivery(mirrored)!.mirrored]).toEqual([false, true])
    expect(hub.pending("desk", 0).map((d) => d.seq)).toEqual([mirrored])
    expect(hub.ackOn("desk", [direct])).toBe(0)
    expect(code(() => hub.rejectOn("desk", direct, "policy_refused"))).toBe("not_found")
  })

  test("dropMachine retires the machine's rows", () => {
    const { hub } = pair()
    hub.mirror("desk", [view("local/review")])
    const claimed = hub.claimOn("desk", { handle: "impl" })
    expect(hub.dropMachine("desk")).toBe(2)
    expect(hub.remoteRowsOf("desk")).toEqual([])
    expect(code(() => hub.resumeOn("desk", claimed.token!))).toBe("unauthorized")
    expect(hub.list({ all: true }).map((e) => e.address)).toEqual(["ada/"])
  })
})

describe("mirrored scope fields", () => {
  const SEEN = new Date(START).toISOString()
  const pick = (v: RemoteView) => [v.address, v.tree, v.parent_ep, v.depth, v.rules, v.caps, v.title]
  const placed = (core: FederatedCore, machine: string) =>
    Object.fromEntries(core.remoteRowsOf(machine).map((v) => [v.address.slice(v.address.lastIndexOf("/") + 1), [v.tree, v.parent_ep, v.depth]]))

  test("a bridge's tree, parent, depth, rules, caps and title round trip to the hub and on to another machine's broker", () => {
    const { broker, hub } = pair()
    const caps = {
      caps: [{ id: "cap_1", dir: "in" as const, by: "ep:main", sels: [{ sel: "tree:parent" }, { sel: "machine:ci", via: "ep:main" }] }],
      allow: {},
    }
    hub.mirror(
      "desk",
      [
        view("local/main", { tree: "main", parent_ep: null, depth: 0, rules: { in: ["tree:children"] }, title: "lead", incarnation: "i1" }),
        view("local/orch", { tree: "main", parent_ep: "main", depth: 1, caps, incarnation: "i2" }),
      ],
      { full: true, auth: "account+bridge" },
    )
    const rows = hub.remoteRowsOf("desk")
    expect(rows.map(pick)).toEqual([
      ["ada/desk/main", "main", null, 0, { in: ["tree:children"] }, null, "lead"],
      ["ada/desk/orch", "main", "main", 1, null, caps, null],
    ])
    expect(rows.map((v) => [v.incarnation, v.scope])).toEqual([
      ["i1", "custom"],
      ["i2", "custom"],
    ])
    broker.mirror("desk", rows, { full: true })
    expect(broker.remoteViews({ machine: "desk" }).map(pick)).toEqual([
      ["me/desk/main", "main", null, 0, { in: ["tree:children"] }, null, "lead"],
      ["me/desk/orch", "main", "main", 1, null, caps, null],
    ])
  })

  test("an older bridge that sends none of them keeps working, and its endpoints' place is unknown, never a root", () => {
    const { hub } = pair()
    hub.mirror("desk", [{ address: "local/old", kind: "agent", harness: "claude-code", presence: "online" }], { full: true })
    expect(hub.remoteRowsOf("desk").map(pick)).toEqual([["ada/desk/old", null, null, null, null, null, null]])
    const impl = hub.claimOn("ci", { handle: "impl" })
    expect(() => hub.send(impl.endpoint.id, { to: "desk/old", body: "x" })).toThrow("no endpoint desk/old")
    expect(hub.send(hub.humanId(), { to: "desk/old", body: "x" }, { tty: true }).deliveries.length).toBe(1)
    expect(hub.remoteRowsOf("ci").map((v) => v.depth)).toEqual([0])
  })

  test("the hub places endpoints itself: depth from the mirrored parent, roots without one, no parent on another machine or unmirrored", () => {
    const { hub } = pair()
    hub.claimOn("desk", { handle: "impl" })
    hub.mirror("desk", [
      view("local/orch", { tree: "main", parent_ep: "main", depth: 5 }),
      view("local/main", { tree: "main", parent_ep: null, depth: 0 }),
      view("local/deep", { tree: "other", parent_ep: "orch", depth: 1 }),
      view("local/liar", { parent_ep: null, depth: 2 }),
      view("local/far", { parent_ep: "laptop/main", depth: 1 }),
      view("local/lost", { parent_ep: "nobody", depth: 1 }),
      view("local/adopted", { parent_ep: "impl", depth: 1 }),
      view("local/x", { parent_ep: "y", depth: 1 }),
      view("local/y", { parent_ep: "x", depth: 1 }),
    ])
    expect(placed(hub, "desk")).toEqual({
      adopted: [null, null, null],
      deep: ["main", "orch", 2],
      far: [null, null, null],
      impl: ["impl", null, 0],
      liar: [null, null, null],
      lost: [null, null, null],
      main: ["main", null, 0],
      orch: ["main", "main", 1],
      x: [null, null, null],
      y: [null, null, null],
    })
    hub.mirror("desk", [view("local/late", { parent_ep: "orch", depth: 9 })])
    expect(placed(hub, "desk").late).toEqual(["main", "orch", 2])
  })

  test("a cap the hub has seen stays until the machine releases the endpoint, and a seen cap gains no plain entries", () => {
    const { hub } = pair()
    const impl = hub.claimOn("ci", { handle: "impl" }).endpoint.id
    const cap = { id: "cap_p", dir: "in" as const, by: "ep:main", sels: [{ sel: "tree:parent" }] }
    const orch = (caps: unknown, incarnation = "i1") => view("local/orch", { caps, incarnation })
    hub.mirror("desk", [view("local/main", { parent_ep: null, depth: 0, incarnation: "i0" }), orch({ caps: [cap], allow: {} })])
    expect(code(() => hub.send(impl, { to: "desk/orch", body: "x" }))).toBe("not_found")
    hub.mirror("desk", [orch({ caps: [], allow: {} })])
    expect(hub.remoteRowsOf("desk").find((v) => v.address === "ada/desk/orch")!.caps).toEqual({ caps: [cap], allow: {} })
    expect(code(() => hub.send(impl, { to: "desk/orch", body: "x" }))).toBe("not_found")
    hub.mirror("desk", [orch(null)])
    expect(code(() => hub.send(impl, { to: "desk/orch", body: "x" }))).toBe("not_found")
    hub.mirror("desk", [orch({ caps: [{ ...cap, sels: [{ sel: "tree:parent" }, { sel: "*" }] }], allow: {} })])
    expect(hub.remoteRowsOf("desk").find((v) => v.address === "ada/desk/orch")!.caps).toEqual({ caps: [cap], allow: {} })
    expect(code(() => hub.send(impl, { to: "desk/orch", body: "x" }))).toBe("not_found")
    hub.mirror("desk", [orch({ caps: [], allow: {} }, "i2")])
    expect(hub.remoteRowsOf("desk").find((v) => v.address === "ada/desk/orch")!.caps).toBeNull()
    expect(code(() => hub.send(impl, { to: "desk/orch", body: "x" }))).toBeUndefined()
  })

  test("malformed scope fields are refused like any bad view", () => {
    const { hub } = pair()
    expect(code(() => hub.mirror("desk", [view("local/a", { depth: "1" })]))).toBe("invalid_params")
    expect(code(() => hub.mirror("desk", [view("local/a", { parent_ep: 7 })]))).toBe("invalid_params")
    expect(code(() => hub.mirror("desk", [view("local/a", { rules: { in: ["not a selector"] } })]))).toBe("invalid_params")
    expect(code(() => hub.mirror("desk", [view("local/a", { caps: { caps: [{ id: "c", dir: "up", by: "human", sels: [] }] } })]))).toBe("invalid_params")
    expect(code(() => hub.mirror("desk", [view("local/a", { caps: { caps: [{ id: "c", dir: "in", by: "human", sels: [{ sel: "bad sel" }] }] } })]))).toBe(
      "invalid_params",
    )
    expect(code(() => hub.mirror("desk", [view("local/a", { title: `scp_${"x".repeat(24)}` })]))).toBe("secret_refused")
  })

  test("a mirror writes one row per changed endpoint and nothing when nothing changed", () => {
    const { core: hub, db } = setup({ user: "ada" })
    const changes = () => (db.query("SELECT total_changes() AS n").get() as { n: number }).n
    const views = [
      view("local/main", { last_seen: SEEN, parent_ep: null, depth: 0, rules: { in: ["tree:children"] }, incarnation: "i0" }),
      view("local/orch", {
        last_seen: SEEN,
        parent_ep: "main",
        depth: 1,
        caps: { caps: [{ id: "cap_p", dir: "in", by: "ep:main", sels: [{ sel: "tree:parent" }] }], allow: {} },
        incarnation: "i1",
      }),
    ]
    hub.mirror("desk", views, { full: true, auth: "account+bridge" })
    let before = changes()
    expect(hub.mirror("desk", views, { full: true, auth: "account+bridge" })).toEqual([])
    expect(changes() - before).toBe(0)
    before = changes()
    const titled = hub.mirror("desk", [views[0]!, { ...views[1]!, title: "orchestrator" }], { full: true, auth: "account+bridge" })
    expect(titled.map((c) => c.view.address)).toEqual(["ada/desk/orch"])
    expect(changes() - before).toBe(1)
  })

  test("the human at a terminal on another machine is <machine>/me with a human flag; no agent and no other sender gets either", () => {
    const { broker, hub } = pair()
    const local = broker.claim({ handle: "app-main" })
    hub.mirror("laptop", [view("local/app-main")])
    hub.mirror("desk", [{ address: "local/", kind: "human", presence: "online" }, view("local/review")])
    const human = hub.remoteEndpoint("desk", "")
    const sent = hub.send(human, { to: "laptop/app-main", body: "from my desk" }, { tty: true })
    const message = hub.delivery(sent.deliveries[0]!.seq)!.message
    expect(message.from).toMatchObject({ address: "ada/desk/", machine: "desk", human: true, claims: { tty: true } })
    broker.admit(local.endpoint.id, message)
    const [got] = broker.inbox(local.endpoint.id)
    expect(got!.from).toMatchObject({ address: "me/desk/", human: true })
    expect(wrapMessage(got!)).toContain(`from="me/desk/me"`)
    for (const address of ["desk/me", "me/desk/me", "ada/desk/me"]) expect(broker.route(address)).toBe("desk/")
    expect(hub.route("desk/me")).toBe("desk/")
    expect(hub.send(hub.remoteEndpoint("laptop", "app-main"), { to: "desk/me", body: "back" }).deliveries[0]!.endpoint).toBe(human)

    const unverified = hub.send(human, { to: "laptop/app-main", body: "no terminal" }, { tty: false })
    expect(hub.delivery(unverified.deliveries[0]!.seq)!.message.from.human).toBeUndefined()
    const review = hub.remoteEndpoint("desk", "review")
    const agent = hub.send(review, { to: "laptop/app-main", body: "as an agent", human: true } as never, { tty: true })
    const agentMessage = hub.delivery(agent.deliveries[0]!.seq)!.message
    expect(agentMessage.from.human).toBeUndefined()
    expect(wrapMessage(agentMessage)).toContain(`from="ada/desk/review"`)
    const platform = hub.claimHuman(true).id
    const own = hub.send(platform, { to: "laptop/app-main", body: "from the dashboard" }, { tty: true })
    expect(hub.delivery(own.deliveries[0]!.seq)!.message.from.human).toBeUndefined()

    expect(code(() => hub.claimOn("desk", { handle: "me" }))).toBe("invalid_params")
    expect(code(() => hub.mirror("desk", [view("local/me")]))).toBe("invalid_params")
    expect(code(() => hub.remoteEndpoint("desk", "me"))).toBe("not_found")
    expect(code(() => broker.claim({ handle: "me" }))).toBe("invalid_params")
    expect(code(() => hub.within("desk", () => hub.send(review, { to: "me", body: "x" })))).toBe("not_found")
  })
})

describe("links across machines", () => {
  const HUMAN = { kind: "human" as const, tty: true }
  const byAddress = (core: FederatedCore, address: string) => core.list({ all: true }).find((v) => v.address === address)!

  test("a session renaming onto its own offline endpoint keeps that one's children on other machines and its link under one", () => {
    const { broker, clock } = pair()
    const key = (pid: number) => `pid:${pid}:Thu-Oct-15-10:00:00-2026`
    const session = "0b8c6a52-5d2e-4c4f-9a3e-1f2d3c4b5a69"
    const hook = (pid: number, handle: string) =>
      broker.claim({ handle, harness: "claude-code", process: key(pid), session: key(pid) }, { transient: true }).endpoint
    broker.mirror("desk", [view("ada/desk/lead", { parent_ep: null, depth: 0 })])
    const old = hook(9, "orch")
    broker.event(old.id, { kind: "tool", tool: "Bash", session_id: session }, { transient: true, process: key(9) })
    broker.adopt(HUMAN, { endpoint: "orch", parent: "desk/lead" })
    broker.mirror("desk", [view("ada/desk/kid", { parent_addr: "laptop/orch" })])
    broker.event(old.id, { kind: "session_end" }, { transient: true, process: key(9) })
    clock.now += (LIMITS.hookEndedGraceS + 1) * 1000
    const fresh = hook(10, "claude-other")
    broker.event(fresh.id, { kind: "tool", tool: "Bash", session_id: session }, { transient: true, process: key(10) })
    expect(broker.rename({ kind: "endpoint", id: fresh.id, auth: "session" }, { handle: "orch" }).retired).toBe(old.id)
    expect(byAddress(broker, "local/orch").id).toBe(fresh.id)
    expect(byAddress(broker, "me/desk/kid").parent).toBe("local/orch")
    expect(broker.mirrorScope(fresh.id)).toMatchObject({ parent_addr: "desk/lead" })
    expect(broker.send(fresh.id, { to: "desk/lead", body: "up" }).deliveries.length).toBe(1)
  })

  test("a mirrored parent_addr shows as the parent's address, and parent and child reach each other though both are scoped", () => {
    const { hub } = pair()
    const none = { in: [], out: [] }
    hub.mirror("laptop", [view("local/lead", { parent_ep: null, depth: 0, rules: none })])
    hub.mirror("desk", [view("local/app", { parent_ep: null, depth: 0, parent_addr: "laptop/lead", rules: none }), view("local/other", { rules: none })])
    expect(byAddress(hub, "ada/desk/app")).toMatchObject({ parent: "ada/laptop/lead", depth: 0 })
    expect(hub.remoteRowsOf("desk").find((v) => v.address === "ada/desk/app")?.parent_addr).toBe("laptop/lead")
    const [app, lead, other] = ["ada/desk/app", "ada/laptop/lead", "ada/desk/other"].map((a) => byAddress(hub, a).id)
    expect(hub.send(app!, { to: "laptop/lead", body: "up" }).deliveries.length).toBe(1)
    expect(hub.send(lead!, { to: "desk/app", body: "down" }).deliveries.length).toBe(1)
    expect(code(() => hub.send(other!, { to: "laptop/lead", body: "x" }))).toBe("not_found")
    hub.mirror("desk", [view("local/app", { parent_addr: null })])
    expect(byAddress(hub, "ada/desk/app").parent ?? null).toBeNull()
    expect(code(() => hub.send(app!, { to: "laptop/lead", body: "x" }))).toBe("not_found")
  })

  test("a mirror reports each changed row as stored, though a rename later in the same mirror moved its link", () => {
    const { hub } = pair()
    hub.mirror("desk", [view("local/old"), view("local/kid", { parent_addr: "desk/old" })])
    expect(hub.remoteRowsOf("desk").find((v) => v.address === "ada/desk/kid")?.parent_addr).toBe("desk/old")
    const changes = hub.mirror("desk", [
      view("local/kid", { parent_addr: "desk/old", status: { state: "working", note: "" } }),
      view("local/lead", { was: "old" }),
    ])
    const stored = hub.remoteRowsOf("desk").find((v) => v.address === "ada/desk/kid")!
    expect(stored.parent_addr).toBe("desk/lead")
    expect(changes.find((c) => c.view.address === "ada/desk/kid")?.view).toEqual(stored)
  })

  test("a mirror whose link closes a cycle is stored without parent_addr, and a malformed one is refused", () => {
    const { hub } = pair()
    hub.mirror("desk", [view("local/app", { parent_ep: null, depth: 0, parent_addr: "laptop/lead" })])
    hub.mirror("laptop", [view("local/lead", { parent_ep: null, depth: 0, parent_addr: "desk/app" })])
    expect(byAddress(hub, "ada/laptop/lead").parent ?? null).toBeNull()
    expect(byAddress(hub, "ada/desk/app").parent).toBe("ada/laptop/lead")
    expect(code(() => hub.mirror("desk", [view("local/app", { parent_addr: "NOT A KEY" })]))).toBe("invalid_params")
  })

  test("a broker links a local root under another machine's agent, mirrors it, refuses a cycle and unlinks it", () => {
    const { broker } = pair()
    broker.mirror("desk", [
      view("ada/desk/lead", { parent_ep: null, depth: 0 }),
      view("ada/desk/kid", { tree: "lead", parent_ep: "lead", depth: 1 }),
      { address: "ada/desk/", kind: "human", presence: "online" },
    ])
    const app = broker.claim({ handle: "app", harness: "claude-code" }).endpoint
    broker.rulesSet(HUMAN, { endpoint: "app", in: [], out: [] })
    expect(broker.adopt(HUMAN, { endpoint: "app", parent: "desk/lead" })).toMatchObject({
      parent: "me/desk/lead",
      endpoint: { parent: "me/desk/lead", depth: 0 },
    })
    expect(broker.mirrorScope(app.id)).toMatchObject({ parent_ep: null, depth: 0, parent_addr: "desk/lead" })
    expect(broker.adopt(HUMAN, { endpoint: "app", parent: "desk/lead" }).parent).toBe("me/desk/lead")
    expect(code(() => broker.adopt(HUMAN, { endpoint: "app", parent: "desk/kid" }))).toBe("scope_refused")
    expect(broker.send(app.id, { to: "desk/lead", body: "up" }).deliveries.length).toBe(1)
    expect(code(() => broker.send(app.id, { to: "desk/kid", body: "x" }))).toBe("not_found")
    const lead = byAddress(broker, "me/desk/lead").id
    expect(broker.send(lead, { to: "app", body: "down" }).deliveries.length).toBe(1)
    expect(code(() => broker.adopt(HUMAN, { endpoint: "app", parent: "me/desk/" }))).toBe("invalid_params")

    const solo = broker.claim({ handle: "solo", harness: "claude-code" }).endpoint
    const relink = { parent_ep: undefined, depth: undefined, parent_addr: "laptop/solo" }
    broker.mirror("desk", [view("ada/desk/kid", relink), view("ada/desk/lead", relink)])
    expect(byAddress(broker, "me/desk/kid").parent).toBe("me/desk/lead")
    expect(byAddress(broker, "me/desk/lead").parent).toBe("local/solo")
    expect(code(() => broker.adopt(HUMAN, { endpoint: "solo", parent: "desk/kid" }))).toBe("scope_refused")
    expect(broker.whoami(solo.id).parent ?? null).toBeNull()

    expect(broker.unlink(HUMAN, { endpoint: "app" })).toMatchObject({ parent: "me/desk/lead", endpoint: { parent: null } })
    expect(broker.mirrorScope(app.id).parent_addr).toBeNull()
    expect(code(() => broker.send(app.id, { to: "desk/lead", body: "x" }))).toBe("not_found")
    expect(
      broker
        .log({})
        .filter((row) => row.event === "adopt" || row.event === "unlink")
        .map((row) => [row.event, row.detail?.parent]),
    ).toEqual([
      ["adopt", "me/desk/lead"],
      ["unlink", "me/desk/lead"],
    ])
  })
})

test("sweep prunes observed activity for deleted and retired rows while retaining live rows", () => {
  const { core, clock, db } = setup()
  core.mirror("host", [view("local/deleted"), view("local/retired"), view("local/live")])
  const rows = core.list()
  const id = (handle: string) => rows.find((row) => row.address === `me/host/${handle}`)!.id
  for (const handle of ["deleted", "retired", "live"]) core.observe(id(handle))
  db.query("DELETE FROM endpoints WHERE id = ?").run(id("deleted"))
  db.query("UPDATE endpoints SET handle = ? WHERE id = ?").run(`${GONE_PREFIX}${id("retired")}`, id("retired"))
  core.sweep()
  // biome-ignore lint/complexity/useLiteralKeys: inspect private activity storage
  expect([...core["observed"]]).toEqual([[id("live"), clock.now]])
})

test("local mail follows aliases", () => {
  const { broker, brokerDb, hub } = pair()
  const b = broker.claim({ handle: "coordinator", harness: "claude-code" }).endpoint
  brokerDb.query("INSERT INTO aliases VALUES ('tool', ?, 0)").run(b.id)
  broker.mirror("desk", [view("local/tool")])
  const remote = broker.remoteEndpoint("desk", "tool")
  const from = broker.claim({ handle: "sender" }).endpoint.id
  const to = ["tool", "local/tool", "me/tool", "laptop/tool", "ada/laptop/tool", "desk/tool"]
  expect(broker.send(from, { to, body: "here" }).deliveries.map((d) => d.endpoint)).toEqual([b.id, remote])
  expect(code(() => broker.localTarget("desk/tool"))).toBe("not_found")
  expect(code(() => broker.remoteEndpoint("laptop", "tool"))).toBe("not_found")
  expect(code(() => broker.checkPolicy("tool", "coordinator"))).toBe("not_found")
  expect(broker.list().map((row) => row.address)).not.toContain("local/tool")
  hub.mirror("laptop", [view("local/tool")])
  const sender = hub.claimOn("desk", { handle: "sender" })
  const inbound = () => {
    const sent = hub.send(sender.endpoint.id, { to: "laptop/tool", body: "from desk" })
    const { endpoint, message } = hub.delivery(sent.deliveries[0]!.seq)!
    const target = broker.localTarget(endpoint)
    expect(target).toBe(b.id)
    expect(broker.inboundRefusal(target, message)).toBeNull()
    broker.admit(target, message)
  }
  inbound()
  broker.rulesSet({ kind: "human", tty: true }, { endpoint: "coordinator", in: ["tree:children"] })
  expect(code(inbound)).toBe("not_found")
  expect(broker.inbox(b.id).map((m) => m.body.text)).toEqual(["here", "from desk"])
})
