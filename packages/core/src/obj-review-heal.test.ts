import { Database } from "bun:sqlite"
import { afterEach, expect, spyOn, test } from "bun:test"
import { RelayCore, type SessionPresence } from "./core"
import { independentReviewer } from "./obj-review"
import type { ObjReview, ObjReviewPolicy } from "./obj-types"
import { RelayError } from "./protocol"
import type { Sql, SqlValue } from "./sql"

const human = { kind: "human", tty: true } as const
const required = { mode: "required", reviewer: "either" } as const
const opened: Database[] = []
afterEach(() => {
  for (const db of opened.splice(0)) db.close()
})

class Broker extends RelayCore {
  controllers = new Map<string, string>()

  localController(id: string) {
    return super.objHost().controller!(id)
  }

  override objHost() {
    const host = super.objHost()
    const { principal, controller } = host
    host.principal = (id) => (id.startsWith("mb_") ? { id, kind: "member", name: id, address: `local/${id}` } : principal(id))
    host.controller = (id) => this.controllers.get(id) ?? controller!(id)
    return host
  }
}

function split(review = true) {
  const db = new Database(":memory:")
  opened.push(db)
  const sql: Sql = { all: <T>(query: string, ...args: SqlValue[]) => db.query(query).all(...args) as T[] }
  const clock = { now: Date.now() }
  const core = new Broker(sql, { hash: (v) => v, now: () => clock.now, transaction: (fn) => db.transaction(fn)() })
  core.migrate()
  const session = { harness: "claude-code", process: "pid:123:fixture" }
  const hook = { ...session, handle: "coordinator", session: "env:team" }
  const a = core.claim({ ...session, handle: "tool", harness_session: "one" }, { instance: "tool" }).endpoint.id
  const b = core.joinSession(hook, "coordinator").id
  core.setWake(a, "claude-inbox")
  core.waker(a, true)
  const live = new Map<string, SessionPresence>([[a, { connections: 1, wakers: 1, sessions: ["one"] }]])
  const repair = () =>
    core.sessionOperation(
      () => live,
      (probe) => core.claim(hook, { transient: true, probe }),
    )
  const heal = () => expect(repair().merge).toMatchObject({ retired: a, survivor: b })
  const worker = core.claim({ handle: "worker", harness: "codex" }).endpoint.id
  const peer = core.claim({ handle: "peer", harness: "codex" }).endpoint.id
  core.controllers.set(a, "mb_session").set(b, "mb_session").set(peer, "mb_peer")
  type Params = Record<string, unknown>
  const call = (method: string, p: Params, id?: string) => core.objCall(id ? { kind: "endpoint", auth: "session", id } : human, method, p) as Params
  const space = call("obj_space_create", { slug: "work", key: "WK", access: "org_write", ...(review && { settings: { review: required } }) }).id as string
  const policy = (review: ObjReviewPolicy, home = space) => call("obj_space_update", { space: home, set: { settings: { review } }, reason: "Change review" })
  const create = (agent?: string) => call("obj_create", { space, kind: "issue", title: "Work", state: "in_review", ...(agent && { agent }) }).id as string
  const release = () => call("obj_release", { agent: a, to: "none" })
  const update = (item: string, set: Params) => call("obj_update", { item, set })
  const ask = (item: string, reviewer = a, by?: string) => {
    const { version, material, latest_id } = call("obj_reviews", { item })
    return call("obj_review_request", { item, reviewer, if_version: version, if_material: material, if_review: latest_id }, by).review as ObjReview
  }
  const decide = (r: ObjReview, by: string, decision = "approved") =>
    call("obj_review_decide", { item: r.item, review: r.id, decision, comment: "Verdict" }, by)
  const round = (r: ObjReview) => sql.all("SELECT * FROM obj_reviews WHERE id = ?", r.id)[0]!
  const items = () => sql.all("SELECT * FROM obj_items ORDER BY id")
  const settings = () => sql.all("SELECT id, settings FROM obj_spaces ORDER BY id")
  const events = () => sql.all("SELECT * FROM obj_events ORDER BY space, seq")
  return { core, db, sql, clock, a, b, worker, peer, repair, heal, call, space, policy, create, release, update, ask, decide, round, items, settings, events }
}

function refused(run: () => unknown, code: string, reason?: string) {
  try {
    run()
  } catch (error) {
    expect(error).toBeInstanceOf(RelayError)
    expect(error).toMatchObject({ code, ...(reason && { detail: { reason } }) })
    return
  }
  throw new Error(`expected ${reason ?? code}`)
}

test("the first identity change after a skipped revision reconciles unrelated rounds", () => {
  const { core, worker, create, ask, round } = split()
  const pending = ask(create(worker))
  core.objectives.transferSession(() => core.adopt(human, { endpoint: "tool", parent: "worker" }))
  expect(round(pending).state).toBe("requested")
  core.adopt(human, { endpoint: "peer", parent: "coordinator" })
  expect(round(pending)).toMatchObject({ state: "dismissed", dismissal: "ineligible" })
})

test("a nested transfer keeps reconciliation deferred until the outer transfer ends", () => {
  const { core, worker, create, ask, round } = split()
  const pending = ask(create(worker))
  core.objectives.transferSession(() => {
    core.objectives.transferSession(() => core.adopt(human, { endpoint: "peer", parent: "coordinator" }))
    core.adopt(human, { endpoint: "tool", parent: "worker" })
    expect(round(pending).state).toBe("requested")
  })
  core.unlink(human, { endpoint: "peer" })
  expect(round(pending)).toMatchObject({ state: "dismissed", dismissal: "ineligible" })
})

test("H1 a survivor retains the local controller and cannot review its own prior work", () => {
  const { core, a, b, worker, create, release, update, ask, heal } = split()
  const controller = core.localController(a)
  expect(controller).toBeTruthy()
  expect(core.localController(b)).toBe(controller)
  const last = create(a)
  const earlier = create(a)
  release()
  update(earlier, { agent: worker })
  update(earlier, { agent: null })
  heal()
  expect(core.localController(a)).toBe(controller)
  expect(core.localController(b)).toBe(controller)
  for (const item of [last, earlier]) refused(() => ask(item, b), "scope_refused", "review_ineligible")

  core.controllers.set(b, "mb_different")
  expect(ask(earlier, b).state).toBe("requested")
  refused(() => ask(last, b), "scope_refused", "review_ineligible")
  const candidate = { id: b, agent: true, controller: "mb_different" }
  const pathAllows = (last_agent: string) => independentReviewer(core.objHost(), candidate, { agent: null, last_agent }, [])
  expect(pathAllows(a)).toBe(true)
  expect(pathAllows(b)).toBe(false)
})

function handback({ worker, create, update, call }: ReturnType<typeof split>) {
  const item = create(worker)
  update(item, { state: "in_progress" })
  call(
    "obj_batch",
    {
      ops: [
        { method: "obj_put", params: { type: "comment", kind: "handback", item, body: "Ready" } },
        { method: "obj_update", params: { item, set: { state: "in_review" } } },
        { method: "obj_release", params: { agent: worker, to: "parent" } },
      ],
    },
    worker,
  )
  return item
}

test("H2 stored defaults follow the survivor in each space and the old name stays message-only", () => {
  const fixture = split()
  const { core, sql, a, b, worker, call, space, policy, heal } = fixture
  const other = call("obj_space_create", { slug: "other", key: "OT", access: "org_write" }).id as string
  const byName = { ...required, default_reviewer: "tool" }
  for (const id of [space, other]) policy(byName, id)
  const generations = () => sql.all("SELECT * FROM obj_review_policy ORDER BY space")
  const before = generations()
  core.takeObjOutbox()
  heal()
  expect(generations()).toEqual(before)
  const events = core.takeObjOutbox().events
  expect(events).toHaveLength(2)
  for (const id of [space, other]) {
    expect(call("obj_spaces", { space: id, reviews: true }).spaces).toMatchObject([{ settings: { review: { default_reviewer: b } } }])
    expect(events.find((e) => e.space === id)?.event).toMatchObject({
      type: "space",
      actor: "system",
      changes: {
        review: { from: { ...required, default_reviewer: a }, to: { ...required, default_reviewer: b } },
        reason: { from: null, to: "the default reviewer's session continued under another endpoint" },
      },
    })
  }
  refused(() => policy(byName), "not_found")
  const item = handback(fixture)
  expect(call("obj_reviews", { item }).reviews).toMatchObject([{ reviewer: b, requested_by: worker, state: "requested" }])
})

test("H2 a private space flags a continued default without membership and asks for a reviewer on hand-back", () => {
  const fixture = split()
  const { core, a, b, worker, call, space, policy, heal } = fixture
  call("obj_space_update", { space, set: { access: "private" } })
  for (const principal of [a, "mb_session", worker]) call("obj_space_member", { space, principal, role: "member" })
  policy({ ...required, default_reviewer: a })
  core.takeObjOutbox()
  heal()
  expect(core.takeObjOutbox().events).toMatchObject([
    {
      space,
      event: {
        type: "space",
        actor: "system",
        changes: {
          review: { from: { default_reviewer: a }, to: { default_reviewer: b } },
          reason: { from: null, to: "the default reviewer's session continued under an endpoint that cannot review in this space" },
        },
      },
    },
  ])
  expect(call("obj_spaces", { space, reviews: true }).spaces).toMatchObject([{ settings: { review: { default_reviewer: b } } }])
  const item = handback(fixture)
  expect(call("obj_records", { type: "comment", item }).records).toMatchObject([{ body: "Ready\n\nA reviewer must be named." }])
  expect(call("obj_reviews", { item }).reviews).toEqual([])
})

test("H2 malformed settings in another space survive a heal unchanged", () => {
  const { sql, b, call, space, policy, settings, heal } = split()
  const other = call("obj_space_create", { slug: "other", key: "OT" }).id as string
  policy({ ...required, default_reviewer: "tool" })
  const malformed = '{"review":'
  sql.all("UPDATE obj_spaces SET settings = ? WHERE id = ?", malformed, other)
  heal()
  expect(settings().find((row) => row.id === other)?.settings).toBe(malformed)
  expect(call("obj_spaces", { space, reviews: true }).spaces).toMatchObject([{ settings: { review: { default_reviewer: b } } }])
})

test("H3 a private space does not transfer the reviewer's membership or subscription", () => {
  const { sql, a, b, space, call, create, ask, round, heal } = split()
  call("obj_space_update", { space, set: { access: "private" } })
  for (const principal of [a, "mb_session"]) call("obj_space_member", { space, principal, role: "member" })
  call("obj_subscribe", { space, on: true }, a)
  const pending = ask(create())
  heal()
  expect(round(pending)).toMatchObject({ reviewer: b, state: "dismissed", dismissal: "ineligible" })
  expect(sql.all("SELECT principal FROM obj_members WHERE space = ? AND principal IN (?, ?)", space, a, b)).toEqual([{ principal: a }])
  expect(sql.all("SELECT principal FROM obj_subs WHERE target = ? AND principal IN (?, ?)", space, a, b)).toEqual([{ principal: a }])
  refused(() => call("obj_reviews", { item: pending.item }, b), "not_found")
})

test("ordinary takeover dismisses the retired reviewer's round without continuing its references", () => {
  const { core, a, worker, create, release, policy, ask, round, items, settings } = split()
  policy({ ...required, default_reviewer: "tool" })
  const earlier = create(a)
  release()
  const pending = ask(create(worker))
  const before = settings()
  core.waker(a, false)
  core.disconnect(a)
  expect(core.rename(human, { endpoint: "coordinator", handle: "tool", take_over: true }).retired).toBe(a)
  expect(round(pending)).toMatchObject({ reviewer: a, state: "dismissed", dismissal: "ineligible" })
  expect(settings()).toEqual(before)
  expect(items().find((row) => row.id === earlier)?.last_agent).toBe(a)
})

test("H3 only the survivor decides a continued request", () => {
  const { core, a, b, worker, peer, create, ask, decide, heal, round } = split()
  const approve = ask(create(worker))
  const revise = ask(create(worker))
  heal()
  const claimant = core.claim({ handle: "tool", harness: "codex" }).endpoint
  expect(claimant.address).toMatch(/^local\/tool-/)
  for (const id of [a, claimant.id, peer, worker]) refused(() => decide(approve, id), "scope_refused")
  expect(round(approve)).toMatchObject({ state: "requested", reviewer: b, reviewer_controller: "mb_session" })
  expect(decide(approve, b).review).toMatchObject({ reviewer: b, state: "approved" })
  expect(decide(revise, b, "changes_requested")).toMatchObject({ review: { reviewer: b, state: "changes_requested" }, wake: { target: worker } })
})

test("H3 a continued requester receives verdicts and the send-back wake", () => {
  const { core, a, b, peer, create, release, ask, decide, heal, round } = split()
  const unused = ask(create(a), peer, a)
  decide(unused, peer)
  const approve = ask(create(a), peer, a)
  const revise = ask(create(a), peer, a)
  release()
  heal()
  expect(round(unused)).toMatchObject({ requested_by: b, state: "approved", used_version: null })
  expect(round(approve).requested_by).toBe(b)
  core.takeObjOutbox()
  decide(approve, peer)
  expect(core.takeObjOutbox().deliveries).toMatchObject([{ endpoints: [b] }])
  expect(decide(revise, peer, "changes_requested")).toMatchObject({ review: { requested_by: b }, wake: { target: b, outcome: "waking" } })
  expect(core.takeObjOutbox().deliveries).toMatchObject([{ endpoints: [b] }])
})

test("H3 the heal rechecks the reviewer binding even when only the requester moved", () => {
  const { core, a, b, peer, space, call, ask, heal, round } = split()
  const item = call("obj_create", { space, kind: "issue", title: "Work" }, a).id as string
  const pending = ask(item, peer, a)
  core.controllers.set(peer, "mb_different")
  heal()
  expect(round(pending)).toMatchObject({ requested_by: b, reviewer: peer, state: "dismissed", dismissal: "ineligible" })
})

test("H3 an unused approval follows the survivor only while eligible with the same controller", () => {
  for (const change of ["none", "placement", "controller"]) {
    const { core, a, b, worker, create, ask, decide, heal, round, update } = split()
    const item = create(worker)
    const approval = ask(item)
    decide(approval, a)
    if (change === "placement") core.adopt(human, { endpoint: "coordinator", parent: "worker" })
    if (change === "controller") core.controllers.set(b, "mb_different")
    expect(round(approval).state).toBe("approved")
    core.takeObjOutbox()
    heal()
    const close = () => update(item, { state: "done" })
    if (change === "none") {
      expect(round(approval)).toMatchObject({ reviewer: b, state: "approved", used_version: null })
      expect(round(approval).reviewer_controller).toBe("mb_session")
      expect(close().state).toBe("done")
    } else {
      expect(round(approval)).toMatchObject({ reviewer: b, state: "dismissed", dismissal: "ineligible" })
      expect(core.takeObjOutbox().events).toMatchObject([{ item, event: { actor: "system", changes: { review: { to: { dismissal: "ineligible" } } } } }])
      refused(close, "scope_refused", "review_required")
    }
  }
})

test("H3 the scoped heal rechecks the survivor even when the subtree lists only descendants", () => {
  const { core, b, worker, peer, create, ask, round, heal } = split()
  const pending = ask(create(worker), b)
  const other = ask(create(worker), peer)
  const hostKey = "host"
  const host = core.objectives[hostKey]
  const revision = host.identityRevision!()
  core.objectives.transferSession(() => {
    core.adopt(human, { endpoint: "tool", parent: "worker" })
    core.adopt(human, { endpoint: "coordinator", parent: "tool" })
  })
  expect(round(pending).state).toBe("requested")

  // Keep the placement writes intact, but omit the survivor from the subtree keys.
  const planKey = "sessionPlan"
  const plan = core[planKey].bind(core)
  core[planKey] = (...args) => {
    const graph = plan(...args)
    if (graph) graph.depths.keys = () => new Map<string, number>().keys()
    return graph
  }
  // A single revision forces the scoped pass. The peer's round keeps it active after continuation.
  host.identityRevision = () => revision + 1
  const scoped = spyOn(host, "descendants")
  heal()
  expect(host.ancestors(b)).toEqual([worker])
  expect(round(pending)).toMatchObject({ reviewer: b, state: "dismissed", dismissal: "ineligible" })
  expect(round(other).state).toBe("requested")
  expect(scoped.mock.calls.at(-1)?.[0]).toContain(b)
})

test("H3 moving a worker's subtree under a reviewer dismisses its pending round during the heal", () => {
  const { core, worker, peer, create, ask, round, heal } = split()
  core.claim({ handle: "parent", harness: "codex" })
  core.adopt(human, { endpoint: "worker", parent: "parent" })
  core.adopt(human, { endpoint: "parent", parent: "tool" })
  core.adopt(human, { endpoint: "coordinator", parent: "peer" })
  const pending = ask(create(worker), peer)
  heal()
  expect(round(pending)).toMatchObject({ state: "dismissed", dismissal: "ineligible" })
})

test("H4 terminal reviewers, requesters, closed agents and contributor history stay as recorded", () => {
  const { a, b, peer, worker, create, ask, decide, update, round, items, release, heal } = split()
  const used = ask(create(worker))
  decide(used, a)
  update(used.item, { state: "done" })
  const sent = ask(create(a), peer, a)
  decide(sent, peer, "changes_requested")
  const dismissed = ask(create(worker))
  update(dismissed.item, { title: "Revised" })
  const closed = create(a)
  update(closed, { state: "canceled" })
  release()
  const history = () => [round(used), round(sent), round(dismissed)]
  const before = history()
  expect(before).toMatchObject([
    { reviewer: a, used_version: 2 },
    { requested_by: a, state: "changes_requested" },
    { reviewer: a, state: "dismissed" },
  ])
  const rows = items()
  heal()
  expect(history()).toEqual(before)
  expect(items()).toEqual(rows.map((row) => (row.last_agent === a ? { ...row, last_agent: b } : row)))
  expect(items().find((row) => row.id === closed)?.agent).toBe(a)
})

test("H5 a store that never enabled review only updates the last agent", () => {
  const { db, sql, b, a, create, release, items, events, settings, heal } = split(false)
  create(a)
  release()
  expect(sql.all("SELECT 1 FROM obj_review_policy WHERE space = ''")).toEqual([])
  const before = { items: items(), events: events(), settings: settings() }
  const queries = spyOn(db, "query")
  heal()
  const writes = queries.mock.calls.filter(([q]) => /UPDATE obj_(reviews|spaces)\b/i.test(q))
  queries.mockRestore()
  expect(writes).toEqual([])
  expect(items()).toEqual([{ ...before.items[0], last_agent: b }])
  expect(events()).toEqual(before.events)
  expect(settings()).toEqual(before.settings)
  expect(sql.all("SELECT * FROM obj_reviews")).toEqual([])
})

function checkWakes(previouslyEnabled: boolean) {
  const { core, sql, clock, a, b, worker, policy, create, release, items, settings, events, heal, call, update } = split(previouslyEnabled)
  if (previouslyEnabled) policy({ mode: "none" })
  else expect(sql.all("SELECT 1 FROM obj_review_policy WHERE space = ''")).toEqual([])
  const item = create(a)
  create(worker)
  release()
  const reviewState = () => ({
    settings: settings(),
    policies: sql.all("SELECT * FROM obj_review_policy ORDER BY space"),
    latest: sql.all("SELECT * FROM obj_review_items"),
    rounds: sql.all("SELECT * FROM obj_reviews"),
  })
  const before = { items: items(), events: events(), review: reviewState() }
  core.takeObjOutbox()
  heal()
  expect(events()).toEqual(before.events)
  expect(call("obj_wake", { item })).toMatchObject({ outcome: "waking", target: b })
  const out = core.takeObjOutbox()
  expect(out.deliveries).toMatchObject([{ endpoints: [b] }])
  expect(out.events).toMatchObject([{ item, event: { type: "woke" } }])
  expect(items()).toEqual(before.items.map((row) => (row.id === item ? { ...row, last_agent: b } : row)))
  expect(reviewState()).toEqual(before.review)

  clock.now += 61_000
  update(item, { state: "in_progress" })
  const sent = core.takeObjOutbox()
  expect(sent.events.find((e) => e.event.type === "woke")?.event.changes).toMatchObject({ wake: { to: { reason: "sent_back", target: b } } })
  expect(sent.deliveries).toMatchObject([{ endpoints: [b] }])
  expect(reviewState()).toEqual(before.review)
}

test("H6 explicit and send-back wakes reach the survivor with review off", () => checkWakes(true))
test("H6b explicit and send-back wakes reach the survivor when review was never enabled", () => checkWakes(false))

test("H7 a failed continuation rolls back the entire heal and its outbox", () => {
  const { core, sql, a, b, worker, create, release, policy, ask, round, items, settings, events, repair, heal } = split()
  policy({ ...required, default_reviewer: "tool" })
  create(a)
  release()
  const pending = ask(create(worker))
  core.send(a, { to: "worker", body: "Before the heal" })
  const snapshot = () => ({
    endpoints: sql.all("SELECT * FROM endpoints ORDER BY id"),
    aliases: sql.all("SELECT * FROM aliases"),
    deliveries: sql.all("SELECT * FROM deliveries ORDER BY seq"),
    messages: sql.all("SELECT * FROM messages ORDER BY id"),
    merges: sql.all("SELECT * FROM audit WHERE event = 'merge'"),
    review: round(pending),
    items: items(),
    settings: settings(),
    events: events(),
  })
  const before = snapshot()
  expect(before.deliveries.some((d) => d.endpoint === a)).toBe(true)
  core.takeObjOutbox()
  const run = core.objectives.principalContinued.bind(core.objectives)
  const fail = spyOn(core.objectives, "principalContinued").mockImplementationOnce((from, to) => {
    run(from, to)
    expect(round(pending).reviewer).toBe(b)
    throw new Error("continuation failed")
  })
  expect(repair).toThrow("continuation failed")
  fail.mockRestore()
  expect(snapshot()).toEqual(before)
  expect(round(pending)).toMatchObject({ reviewer: a, state: "requested" })
  expect(core.takeObjOutbox()).toEqual({ events: [], deliveries: [], chats: [] })
  heal()
  expect(round(pending)).toMatchObject({ reviewer: b, state: "requested" })
})

test("H8 an open assignment blocks the heal and all review changes until release", () => {
  const { sql, a, b, worker, create, release, policy, ask, round, items, settings, events, repair, heal } = split()
  policy({ ...required, default_reviewer: "tool" })
  const pending = ask(create(worker))
  create(a)
  const snapshot = () => ({ review: round(pending), items: items(), settings: settings(), events: events() })
  const before = snapshot()
  expect(repair().merge).toBeUndefined()
  expect(sql.all("SELECT * FROM aliases")).toEqual([])
  expect(snapshot()).toEqual(before)
  release()
  heal()
  expect(round(pending)).toMatchObject({ reviewer: b, state: "requested" })
})
