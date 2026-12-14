import { Database } from "bun:sqlite"
import { expect, test } from "bun:test"
import { RelayCore } from "./core"
import type { ScopeActor } from "./protocol"

const HUMAN: ScopeActor = { kind: "human", tty: true }

let db: Database

function setup(failOn?: () => boolean, failObjective?: () => boolean, now = Date.now) {
  db = new Database(":memory:")
  const core = new RelayCore(
    {
      all: <T>(query: string, ...params: (string | number | null)[]) => {
        if (failOn?.() && query.startsWith("INSERT INTO audit") && params.includes("scope_place")) throw new Error("disk full")
        if (failObjective?.() && query.startsWith("UPDATE endpoints SET objective")) throw new Error("disk full")
        return db.query(query).all(...params) as T[]
      },
    },
    { now, hash: (v) => new Bun.CryptoHasher("sha256").update(v).digest("hex"), transaction: (fn) => db.transaction(fn)() },
  )
  core.migrate()
  return core
}

test("a claim that rolls back takes back the objectives events its grant mapping queued", () => {
  let fail = false
  const core = setup(() => fail)
  const lead = core.claim({ handle: "lead", harness: "codex" }).endpoint.id
  core.objCall(HUMAN, "obj_space_create", { slug: "scp", key: "SCP" })
  core.objCall(HUMAN, "obj_space_member", { space: "scp", principal: "local/lead", role: "member", tree: true })
  const lane = core.objCall(HUMAN, "obj_create", { space: "scp", kind: "project", title: "lane", agent: "local/lead" }) as { id: string }
  core.takeObjOutbox()
  const { token } = core.grant({ kind: "endpoint", id: lead, auth: "session" }, { name: "w", objective: { item: lane.id, kind: "issue" } })
  fail = true
  expect(() => core.claim({ handle: "w", harness: "codex", grant: token } as never)).toThrow()
  expect(core.takeObjOutbox()).toEqual({ deliveries: [], events: [], chats: [] })
})

test("a grant mapping whose endpoint write fails maps nothing and the claim still succeeds", () => {
  let fail = false
  const core = setup(undefined, () => fail)
  const lead = core.claim({ handle: "lead", harness: "codex" }).endpoint.id
  core.objCall(HUMAN, "obj_space_create", { slug: "scp", key: "SCP" })
  core.objCall(HUMAN, "obj_space_member", { space: "scp", principal: "local/lead", role: "member", tree: true })
  const lane = core.objCall(HUMAN, "obj_create", { space: "scp", kind: "project", title: "lane", agent: "local/lead" }) as { id: string }
  core.takeObjOutbox()
  const { token } = core.grant({ kind: "endpoint", id: lead, auth: "session" }, { name: "w", objective: { item: lane.id, kind: "issue" } })
  fail = true
  const w = core.claim({ handle: "w", harness: "codex", grant: token } as never).endpoint
  fail = false
  expect(w.objective).toBeUndefined()
  expect((core.objCall(HUMAN, "obj_items", { space: "scp" }) as { items: { title: string }[] }).items.map((i) => i.title)).toEqual(["lane"])
  expect(core.takeObjOutbox()).toEqual({ deliveries: [], events: [], chats: [] })
})

test("a grant mapping whose endpoint lookup fails maps nothing and the claim still succeeds", () => {
  const core = setup()
  const lead = core.claim({ handle: "lead", harness: "codex" }).endpoint.id
  core.objCall(HUMAN, "obj_space_create", { slug: "scp", key: "SCP" })
  core.objCall(HUMAN, "obj_space_member", { space: "scp", principal: "local/lead", role: "member", tree: true })
  const lane = core.objCall(HUMAN, "obj_create", { space: "scp", kind: "project", title: "lane", agent: "local/lead" }) as { id: string }
  const { token } = core.grant({ kind: "endpoint", id: lead, auth: "session" }, { name: "w", objective: { item: lane.id, kind: "issue" } })
  const hooks = core as unknown as { objMapGrant(grant: unknown, endpoint: string): void; byId(id: string): unknown }
  const map = hooks.objMapGrant.bind(core)
  const byId = hooks.byId.bind(core)
  let mapping = false
  hooks.objMapGrant = (grant, endpoint) => {
    mapping = true
    try {
      map(grant, endpoint)
    } finally {
      mapping = false
    }
  }
  hooks.byId = (id) => {
    if (mapping) throw new Error("disk full")
    return byId(id)
  }
  const w = core.claim({ handle: "w", harness: "codex", grant: token } as never).endpoint
  expect(w.objective).toBeUndefined()
  expect((core.objCall(HUMAN, "obj_items", { space: "scp" }) as { items: { title: string }[] }).items.map((i) => i.title)).toEqual(["lane"])
})

test("an endpoint shows its objective only while it works on the open item", () => {
  const core = setup()
  const lead = core.claim({ handle: "lead", harness: "codex" }).endpoint.id
  core.objCall(HUMAN, "obj_space_create", { slug: "scp", key: "SCP" })
  core.objCall(HUMAN, "obj_space_member", { space: "scp", principal: "local/lead", role: "member", tree: true })
  const lane = core.objCall(HUMAN, "obj_create", { space: "scp", kind: "project", title: "lane", agent: "local/lead" }) as { id: string }
  const { token } = core.grant({ kind: "endpoint", id: lead, auth: "session" }, { name: "w", objective: { item: lane.id, kind: "issue" } })
  const w = core.claim({ handle: "w", harness: "codex", grant: token } as never).endpoint
  expect(w.objective?.short_id).toBe("SCP-2")
  core.objCall(HUMAN, "obj_update", { item: "SCP-2", set: { state: "done" } })
  expect(core.whoami(w.id).objective).toBeUndefined()
})

test("an agent hibernated with a revive record reports its session and directory to objectives", () => {
  const core = setup()
  const lane = core.claim({ handle: "lane", harness: "codex" }).endpoint.id
  const ref = JSON.stringify({ harness: "claude", session: "sess-1", cwd: "/work/lane", argv: ["claude", "--resume", "sess-1"] })
  core.hibernate({ kind: "endpoint", id: lane, auth: "session" }, { wake: "revive", ref })
  const state = (core as unknown as { objEndpoint(id: string): { harness: string; session: string | null; cwd: string | null } }).objEndpoint(lane)
  expect(state).toMatchObject({ harness: "claude", session: "sess-1", cwd: "/work/lane" })
})

test("a provider's frames are delivered once by id, a status frame skips the scope decision, and a closed item clears the objective", () => {
  const core = setup()
  const lead = core.claim({ handle: "lead", harness: "codex" }).endpoint.id
  const obj = { space: "s", item: "it_1", seq: 1, type: "assigned" }
  const frame = { id: "f1", from: null, to: lead, kind: "status" as const, text: "assigned", thread: "obj:it_1", via: "local/#obj.s.1", obj }
  expect(core.objProviderMessage(frame)).toBe(true)
  expect(core.objProviderMessage(frame)).toBe(false)
  expect(core.takeObjOutbox().deliveries.length).toBe(1)
  core.objSetObjective(lead, { item: "it_1", short_id: "S-1", address: "local/s/S-1" })
  core.objClearObjective("it_1", "ep_other")
  expect((db.query(`SELECT objective FROM endpoints WHERE id = ?`).get(lead) as { objective: string | null }).objective).not.toBeNull()
  core.objClearObjective("it_1", null)
  expect((db.query(`SELECT objective FROM endpoints WHERE id = ?`).get(lead) as { objective: string | null }).objective).toBeNull()
})

test("due provider jobs put answers after the rest, so registrations queued after many answers still run", () => {
  const core = setup()
  for (let i = 0; i < 60; i++) core.objJobAdd("obj_answered", { message: `msg_${i}`, reply: `r_${i}` }, 0)
  for (let i = 0; i < 60; i++) core.objJobAdd("obj_ask_sent", { comment: `cmt_${i}`, message: `msg_${i}` }, 0)
  const due = core.objJobsDue()
  expect(due).toHaveLength(50)
  expect(due.every((j) => j.kind === "obj_ask_sent")).toBe(true)
  for (const job of due) core.objJobDone(job.id, false, 0)
  expect(core.objJobsDue().map((j) => `${j.kind}:${(j.payload as { message: string }).message}`)).toEqual([
    ...Array.from({ length: 10 }, (_, i) => `obj_ask_sent:msg_${50 + i}`),
    ...Array.from({ length: 40 }, (_, i) => `obj_answered:msg_${i}`),
  ])
})

test("objJobDrop removes the matching copy and leaves a malformed job untouched", () => {
  const core = setup()
  core.objJobAdd("obj_idem_store", { caller: "ep_h", key: "k", result: null }, 0)
  db.run(`INSERT INTO obj_host_jobs (kind, payload, attempts, next_at) VALUES ('obj_idem_store', '{not json', 0, 0)`)
  core.objJobDrop("obj_idem_store", "ep_h", "k")
  expect(db.query(`SELECT payload FROM obj_host_jobs`).all()).toEqual([{ payload: "{not json" }])
})

test("objAskRegistering ignores a malformed registration", () => {
  const core = setup()
  core.objJobAdd("obj_ask_sent", { comment: "cmt_1", message: "msg_1" }, 0)
  db.run(`INSERT INTO obj_host_jobs (kind, payload, attempts, next_at) VALUES ('obj_ask_sent', '{not json', 0, 0)`)
  expect(core.objAskRegistering("msg_1")).toBe(true)
  expect(core.objAskRegistering("msg_2")).toBe(false)
})

test("objJobsDue discards malformed jobs only when due and keeps valid jobs moving", () => {
  let now = 100
  const core = setup(undefined, undefined, () => now)
  core.objJobAdd("obj_ask_sent", { message: "msg_1" }, 0)
  db.run(`INSERT INTO obj_host_jobs (kind, payload, attempts, next_at) VALUES ('obj_ask_sent', '{not json', 0, 0), ('provider_grant_map', '{not json', 0, 200)`)
  const grant = core.objJobAdd("provider_grant_map", { endpoint: "ep_a", target: "t" }, 0)
  expect(core.objJobsDue().map((job) => job.kind)).toEqual(["obj_ask_sent", "provider_grant_map"])
  expect(db.query(`SELECT next_at FROM obj_host_jobs WHERE payload = '{not json'`).all()).toEqual([{ next_at: 200 }])
  now = 200
  expect(core.objJobsDue().map((job) => job.id)).toContain(grant)
  expect(db.query(`SELECT * FROM obj_host_jobs WHERE payload = '{not json'`).all()).toEqual([])
})

test("a malformed grant job does not roll back a new provider grant", () => {
  const core = setup()
  core.objExternal = {
    binding: () => ({ home: "h", target: "t" }),
    mapGrant() {},
    answered() {},
    release() {},
  }
  const lead = core.claim({ handle: "lead", harness: "codex" }).endpoint.id
  const { token } = core.grant({ kind: "endpoint", id: lead, auth: "session" }, { name: "w", objective: { item: "obj_1" } })
  core.objJobsDue()
  db.run(`INSERT INTO obj_host_jobs (kind, payload, attempts, next_at) VALUES ('provider_grant_map', '{not json', 0, 0)`)
  const worker = core.claim({ handle: "w", harness: "codex", grant: token } as never).endpoint
  expect(core.objJobsDue()).toMatchObject([{ kind: "provider_grant_map", payload: { endpoint: worker.id } }])
})

test("planning a provider send ignores malformed sends during expiry", () => {
  const core = setup()
  core.objProviderSend("ep_h", "k")
  db.run(`INSERT INTO obj_host_sends VALUES ('ep_h', 'other', '{not json')`)
  const send = { home: "h", target: "t", state: "planned", expires: Date.now() } as const
  expect(core.objProviderSend("ep_h", "k", send)).toEqual(send)
  expect(db.query(`SELECT value FROM obj_host_sends WHERE key = 'other'`).get()).toEqual({ value: "{not json" })
})

test("objFinishDone does not expire a malformed provider job", () => {
  const core = setup()
  const job = core.objJobAdd("provider_idem_store", { expected_op: "op", result: null }, 0)
  core.objProviderSend("ep_h", "k", { home: "h", target: "t", state: "forget", op_id: "op", expires: 0, job })
  db.run(`UPDATE obj_host_jobs SET payload = '{not json' WHERE id = ?`, [job])
  expect(core.objFinishDone(job, "ep_h", "k", "op", "expired", "binding_changed")).toBe(false)
  expect(core.objJobLive(job)).toBe(true)
})

test("provider jobs wait for their time, back off on a retry and go once done; the provider cursor persists", () => {
  const core = setup()
  core.objJobAdd("obj_release", { agent: "ep_x", to: "none" }, 0)
  const [job] = core.objJobsDue()
  expect(job).toMatchObject({ kind: "obj_release", payload: { agent: "ep_x" }, attempts: 0 })
  core.objJobDone(job!.id, true, job!.attempts)
  expect(core.objJobsDue()).toEqual([])
  core.objJobDone(job!.id, false, 1)
  expect(db.query(`SELECT * FROM obj_host_jobs`).all()).toEqual([])
  expect(core.objState("provider_cursor")).toBeNull()
  core.objState("provider_cursor", "c9")
  expect(core.objState("provider_cursor")).toBe("c9")
})

test("the principals a provider is given carry a group admin grant only while its group is the one it was granted on", () => {
  const core = setup()
  const main = core.claim({ handle: "main", harness: "codex" }).endpoint.id
  core.claim({ handle: "x", harness: "codex" })
  const asMain: ScopeActor = { kind: "endpoint", id: main, auth: "session" }
  const adminOf = (handle: string) => core.objPrincipalRecords().find((r) => r.name === handle)?.admin_groups
  core.group(asMain, { action: "create", name: "team" })
  core.admin(HUMAN, { action: "grant", subject: "x", group: "team" })
  expect(adminOf("x")).toEqual(["team"])
  const before = core.objPrincipalStamp()
  core.group(asMain, { action: "drop", name: "team" })
  core.group(asMain, { action: "create", name: "team" })
  expect(core.objPrincipalStamp()).not.toBe(before)
  expect(adminOf("x")).toEqual([])
})

test("a provider message whose delivery fails is not marked handled, so its redelivery lands", () => {
  let fail = false
  db = new Database(":memory:")
  const core = new RelayCore(
    {
      all: <T>(query: string, ...params: (string | number | null)[]) => {
        if (fail && query.startsWith("INSERT INTO messages")) throw new Error("disk full")
        return db.query(query).all(...params) as T[]
      },
    },
    { hash: (v) => v, transaction: (fn) => db.transaction(fn)() },
  )
  core.migrate()
  const lead = core.claim({ handle: "lead", harness: "codex" }).endpoint.id
  const frame = { id: "f1", from: null, to: lead, kind: "message" as const, text: "hello", thread: "obj:x", via: null, obj: null }
  fail = true
  expect(() => core.objProviderMessage(frame)).toThrow("disk full")
  fail = false
  expect(core.objProviderMessage(frame)).toBe(true)
  expect(core.objProviderMessage(frame)).toBe(false)
})

test("unlinking an agent changes the principals a provider is given, so it is sent them again", () => {
  const core = setup()
  core.claim({ handle: "lead", harness: "codex" })
  core.claim({ handle: "w", harness: "codex" })
  const tty: ScopeActor = { kind: "human", tty: true }
  core.adopt(tty, { endpoint: "w", parent: "lead" })
  const linked = core.objPrincipalStamp()
  core.unlink(tty, { endpoint: "w" })
  expect(core.objPrincipalStamp()).not.toBe(linked)
})

test("replacing one admin grant with another changes the principals a provider is given", () => {
  const core = setup()
  core.claim({ handle: "adm", harness: "codex" })
  core.claim({ handle: "a", harness: "codex" })
  core.claim({ handle: "b", harness: "codex" })
  core.admin(HUMAN, { action: "grant", subject: "adm", tree: "a" })
  const before = core.objPrincipalStamp()
  core.admin(HUMAN, { action: "revoke", subject: "adm", tree: "a" })
  core.admin(HUMAN, { action: "grant", subject: "adm", tree: "b" })
  expect(core.objPrincipalStamp()).not.toBe(before)
})

test("the generations of client_id keys expire with the host's copies, a day after they were set", () => {
  db = new Database(":memory:")
  const clock = { now: 1_800_000_000_000 }
  const core = new RelayCore(
    { all: <T>(query: string, ...params: (string | number | null)[]) => db.query(query).all(...params) as T[] },
    { hash: (v) => v, transaction: (fn) => db.transaction(fn)(), now: () => clock.now },
  )
  core.migrate()
  const first = core.objIdemGen("ep_a", "k1", true)
  expect(first).not.toBe("")
  expect(core.objIdemGen("ep_a", "k1")).toBe(first)
  clock.now += 86_400_000 + 1
  core.objIdemGen("ep_a", "k2", true)
  expect(core.objIdemGen("ep_a", "k1")).toBe("")
  expect(db.query("SELECT COUNT(*) AS n FROM obj_host_idem").get()).toEqual({ n: 1 })
})

test("grant spends have distinct random ids even in one millisecond", async () => {
  const { grantSpendId } = await import("./core")
  const at = 1_800_000_000_123
  const ids = new Set(Array.from({ length: 10 }, () => grantSpendId(at)))
  expect(ids.size).toBe(10)
  for (const id of ids) expect(id).toMatch(/^g_1800000000123_[0-9a-f]{32}$/)
  expect(grantSpendId(0)).toMatch(/^g_0_[0-9a-f]{32}$/)
})

function orgGrants(core: RelayCore) {
  core.objRefHome = () => "org"
  const link = { target: "desk" as string | null, redact: false, connected: () => true, drain: () => {} }
  core.objBridge = link
  const lead = core.claim({ handle: "lead", harness: "codex" }).endpoint.id
  const issue = (name: string, auth: "session" | "lineage" = "session") =>
    core.grant({ kind: "endpoint", id: lead, auth }, { name, objective: { item: "acme/work/W-1", kind: "issue" } }).token
  const claim = (handle: string, grant: string) => {
    const process = `pid:${handle.charCodeAt(0)}:Thu-Oct-15-10:00:00-2026`
    return core.claim({ handle, harness: "codex", grant, process, lineage: [process], cwd: "/work" }).endpoint
  }
  return { link, issue, claim }
}

test("a rolled back claim leaves no bridge job, and a queue write failure rolls back only the mapping", () => {
  let failing = false
  let queue = false
  const core = setup(
    () => failing,
    () => queue,
  )
  const { issue, claim } = orgGrants(core)
  const first = issue("w")
  failing = true
  expect(() => claim("w", first)).toThrow("disk full")
  expect(core.objGrantDue()).toEqual([])
  failing = false
  queue = true
  expect(claim("w", first).objective).toBeUndefined()
  expect(core.objGrantDue()).toEqual([])
  queue = false
  expect(claim("other", issue("other")).objective).toBeUndefined()
  expect(core.objGrantDue()).toHaveLength(1)
})

test("org mapping needs the same binding and issuer holder, and never attests lineage", () => {
  const core = setup()
  const { link, issue, claim } = orgGrants(core)
  link.target = null
  const early = issue("early")
  link.target = "desk"
  claim("early", early)
  const before = issue("before")
  link.target = "new"
  claim("before", before)
  claim("reader", issue("reader", "lineage"))
  const moved = issue("moved")
  db.run("UPDATE endpoints SET spawned_at = 1 WHERE handle = 'lead'")
  claim("moved", moved)
  expect(core.objGrantDue()).toEqual([])
  claim("late", issue("late"))
  const job = core.objGrantDue()[0]!
  expect(core.objGrantActive(job)).toBe(true)
  db.run("UPDATE endpoints SET spawned_at = 2 WHERE handle = 'late'")
  expect(core.objGrantActive(job)).toBe(false)
})

test("a spent grant starts no second job, and a second spend waits for the first without installing its answer", () => {
  const core = setup()
  const { issue, claim } = orgGrants(core)
  const grant = issue("w")
  const worker = claim("w", grant)
  const first = core.objGrantDue()[0]!
  core.disconnect(worker.id)
  expect(claim("w", grant).id).toBe(worker.id)
  core.disconnect(worker.id)
  expect(claim("w", issue("w")).id).toBe(worker.id)
  expect(db.query("SELECT * FROM obj_bridge_grants").all()).toHaveLength(2)
  core.objGrantRetry(first, 60_000)
  expect(core.objGrantDue()).toEqual([])
  core.objGrantReconnect()
  expect(core.objGrantDue().map((j) => j.op_id)).toEqual([first.op_id])
  const answer = { endpoint: "ep_hub", mapping: { item: "obj_org", short_id: "W-2", address: "acme/work/W-2" } }
  core.objGrantAnswered(first, answer)
  const second = core.objGrantDue()[0]!
  expect(second.op_id).not.toBe(first.op_id)
  expect(core.objGrantActive(second)).toBe(true)
  core.objGrantAnswered(second, answer)
  const pending = core.objGrantDue()[0]!
  expect(pending.spend).toBeNull()
  expect(core.whoami(worker.id).objective).toBeUndefined()
  core.objGrantConfirmed(pending)
  core.objClearObjective("obj_org", null)
  expect(core.whoami(worker.id).objective).toEqual(answer.mapping)
  core.objGrantReconnect()
  expect(core.whoami(worker.id).objective).toBeUndefined()
})

function queuedWorker() {
  const clock = { now: 1_800_000_000_000 }
  const core = setup(undefined, undefined, () => clock.now)
  const { claim, issue } = orgGrants(core)
  const worker = claim("w", issue("w"))
  const job = core.objGrantDue()[0]!
  const confirm = () => {
    const mapping = { item: "obj_org", short_id: "W-2", address: "acme/work/W-2" }
    core.objGrantAnswered(job, { endpoint: "ep_hub", mapping })
    core.objGrantConfirmed(core.objGrantDue()[0]!)
    return mapping
  }
  return { core, clock, worker, job, claim, issue, confirm }
}

test("a bridge spend expires at its deadline even during backoff and the sweep clears its worker", () => {
  const { core, clock, worker, job } = queuedWorker()
  expect(job.expires_at).toBe(clock.now + 86_400_000)
  clock.now = job.expires_at - 1
  expect(core.objGrantActive(job)).toBe(true)
  core.objGrantRetry(job, 1000, 60)
  expect(core.objGrantDue()).toEqual([])
  core.sweep()
  const spend = () => db.query("SELECT obj_spend FROM endpoints WHERE id = ?").get(worker.id)
  expect(spend()).toEqual({ obj_spend: job.op_id })
  clock.now++
  expect(core.objGrantActive(job)).toBe(false)
  expect(core.objGrantDue()).toMatchObject([{ op_id: job.op_id }])
  core.sweep()
  expect(core.objGrantDue()).toEqual([])
  expect(spend()).toEqual({ obj_spend: null })
})

test("a stalled refresh hides a confirmed objective at 60 seconds without a failed read", () => {
  const { core, clock, worker, confirm } = queuedWorker()
  const mapping = confirm()
  clock.now += 44_999
  expect(core.objGrantDue()).toEqual([])
  clock.now++
  expect(core.objGrantDue()).toHaveLength(1)
  clock.now += 14_999
  expect(core.whoami(worker.id).objective).toEqual(mapping)
  clock.now++
  expect(core.whoami(worker.id).objective).toBeUndefined()
})

test("external provider mappings neither overwrite a bridge view nor inherit an org parent", () => {
  const { core, worker, claim, issue, confirm } = queuedWorker()
  const mapping = confirm()
  const local = { item: "obj_local", short_id: "L-1", address: "local/work/L-1" }
  core.objSetObjective(worker.id, local)
  expect(core.whoami(worker.id).objective).toEqual(mapping)
  const calls: unknown[] = []
  core.objExternal = {
    mapGrant(params) {
      calls.push(params)
      core.objSetObjective(params.endpoint, local)
    },
    release() {},
    answered() {},
  }
  core.objRefHome = () => "local"
  const sub = core.grant({ kind: "endpoint", id: worker.id, auth: "session" }, { name: "sub", objective: { item: local.item } })
  claim("sub", sub.token)
  expect(calls).toHaveLength(1)
  expect(calls[0]).not.toHaveProperty("granter_item")
  core.disconnect(worker.id)
  expect(claim("w", issue("w")).id).toBe(worker.id)
  expect(calls).toHaveLength(2)
  expect(core.whoami(worker.id).objective).toEqual(local)
  expect(db.query("SELECT obj_spend FROM endpoints WHERE id = ?").get(worker.id)).toEqual({ obj_spend: null })
})
