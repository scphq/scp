import { Database } from "bun:sqlite"
import { expect, spyOn, test } from "bun:test"
import { RelayCore } from "./core"
import { independentReviewer, reviewMaterial } from "./obj-review"
import type { ObjCaller, ObjReview, ObjReviewPolicy } from "./obj-types"
import { world } from "./objectives.test-helpers"
import { RelayError } from "./protocol"

type Params = Record<string, unknown>
const required = { mode: "required", reviewer: "either" } as const
const none = { mode: "none" } as const
const url = "https://example.invalid/pr/8"
const pr = { url, kind: "pr", meta: { sha: "1".repeat(40) } }
const vector1 = "07bd3982ea04530f0616e4d301115877abb79836b5658f2641842fb04f21fdc3"
const vector2 = "91f34c94a07f6996d4d216c803679ef6220e6c9ca8dd6935f8028a4941b7475e"

function refused(fn: () => unknown, code: string, reason?: string, extra: Params = {}) {
  try {
    fn()
  } catch (e) {
    expect(e).toBeInstanceOf(RelayError)
    expect(e).toMatchObject({ code, ...(reason || Object.keys(extra).length ? { detail: { ...(reason ? { reason } : {}), ...extra } } : {}) })
    return
  }
  throw new Error(`expected ${reason ?? code}`)
}

function fixture(policy: ObjReviewPolicy | null = required, access = "org_write", fields: Params = {}) {
  const w = world()
  let revision = 0
  w.host.identityRevision = () => revision
  const admin = w.human
  const bindings = new Map<string, string | null>()
  const unknown = new Set<string>()
  const human = (principal: string): ObjCaller => {
    w.principals.set(principal, { id: principal, kind: "member", name: principal, address: `local/${principal}` })
    return { principal, kind: "member", steward: false }
  }
  const agent = (id: string, controller: ObjCaller | null) => {
    bindings.set(id, controller?.principal ?? null)
    return w.agent(id)
  }
  w.host.controller = (id) => (bindings.has(id) ? bindings.get(id)! : w.principals.has(id) ? id : null)
  w.host.verifiedRoot = (id) => !unknown.has(id) && !w.parents.has(id) && !!w.principals.get(id)?.address
  const peer = human("mb_peer")
  const owner = human("mb_owner")
  const root = agent("ep_root", peer)
  const worker = agent("ep_worker", owner)
  const call = (method: string, p: Params, as = admin) => w.call(as, method, p)
  const space = call("obj_space_create", { slug: "work", key: "WK", access, ...(policy ? { settings: { review: policy } } : {}) })
  const create = (fields: Params = {}, as = admin) => call("obj_create", { space: space.id, kind: "issue", title: "Work", ...fields }, as)
  const id = create(fields).id as string
  const set = (set: Params, item = id, as = admin) => call("obj_update", { item, set }, as)
  const get = (item = id) => call("obj_get", { item, reviews: true })
  const list = (options: Params = {}, as = admin) => call("obj_reviews", { item: id, ...options }, as)
  const params = (reviewer: ObjCaller = root, item = id) => {
    const { version, review } = get(item)
    return { item, reviewer: reviewer.principal, if_version: version, if_material: review.material, if_review: review.latest?.id ?? null }
  }
  const ask = (reviewer = root, as = admin, item = id) => call("obj_review_request", params(reviewer, item), as).review as ObjReview
  const deny = (reviewer: ObjCaller, as = admin) => refused(() => ask(reviewer, as), "scope_refused", "review_ineligible")
  const decide = (r: ObjReview, as = root, options: Params = {}) =>
    call("obj_review_decide", { item: r.item, review: r.id, decision: "approved", ...options }, as).review as ObjReview
  const member = (who: ObjCaller, role = "member", tree = false) => call("obj_space_member", { space: space.id, principal: who.principal, role, tree })
  const change = (review: unknown, as = admin) => call("obj_space_update", { space: space.id, set: { settings: { review } }, reason: "Policy change" }, as)
  const link = (fields: Params = {}, as = admin) => call("obj_put", { type: "link", item: id, ...pr, ...fields }, as)
  const close = () => set({ state: "done" })
  const blocked = () => refused(close, "scope_refused", "review_required")
  return {
    ...w,
    identityChanged: () => revision++,
    bindings,
    unknown,
    human,
    agent,
    admin,
    root,
    worker,
    peer,
    owner,
    space,
    id,
    call,
    create,
    set,
    get,
    list,
    params,
    ask,
    deny,
    decide,
    member,
    change,
    link,
    close,
    blocked,
  }
}

test("digest vectors pin the PR head and ignore checks", () => {
  const item = { title: "Retry", body: "Handle empty responses.", child_epoch: 0 }
  expect(reviewMaterial(item, [pr])).toBe(vector1)
  const refreshed = { ...pr, meta: { ...pr.meta, checks: "ok" } }
  expect(reviewMaterial(item, [refreshed])).toBe(vector1)
  expect(reviewMaterial(item, [{ ...pr, meta: { sha: "2".repeat(40) } }])).toBe(vector2)
  const f = fixture(null, "org_write", { title: item.title, body: item.body })
  f.link()
  expect(f.get().review.material).toBe(vector1)
  f.link({ meta: { sha: "2".repeat(40) } })
  expect(f.list().material).toBe(vector2)
})

test("digest preserves Unicode and escapes, unsigned UTF-8 URL order and decimal epoch", () => {
  const item = { title: 'e\u0301"\\', body: "\b\t\n\f\r\x01\x1f", child_epoch: 12 }
  const links = [
    { ...pr, url: "https://x/😀", kind: "doc" },
    { ...pr, url: "https://x/\ue000", meta: { sha: "" } },
  ]
  const digest = "4118c5ec330ff51a4217a5faaa16ae0db777c67cfc7b6da651623e7e6c85cd04"
  expect(reviewMaterial(item, links)).toBe(digest)
  expect(reviewMaterial(item, links.reverse())).toBe(digest)
  expect(reviewMaterial({ ...item, title: item.title.normalize() }, links)).not.toBe(digest)
})

test("P1 worker controller and owner remain excluded after release", () => {
  const f = fixture()
  f.set({ owner: f.peer.principal, agent: f.worker.principal })
  f.deny(f.owner)
  f.deny(f.peer)
  f.call("obj_release", { agent: f.worker.principal })
  f.deny(f.owner)
  f.deny(f.peer)
})

test("P2 worker, cross-machine ancestor and descendant in both agent slots", () => {
  const f = fixture()
  const child = f.agent("ep_child", f.human("mb_child"))
  f.parents.set(f.worker.principal, f.root.principal)
  f.parents.set(child.principal, f.worker.principal)
  f.principals.get(f.worker.principal)!.address = "local/remote/worker"
  f.set({ agent: f.worker.principal })
  for (const release of [false, true]) {
    if (release) f.set({ agent: null })
    for (const reviewer of [f.worker, f.root, child]) f.deny(reviewer)
    expect(f.ask(f.peer).state).toBe("requested")
    expect(f.ask(f.agent("ep_other", f.peer)).state).toBe("requested")
  }
})

test("P3 sibling and cousin path intersection excludes only the related endpoint", () => {
  const f = fixture()
  const candidate = { id: f.root.principal, agent: true, controller: f.peer.principal }
  f.parents.set(f.root.principal, "ep_common")
  for (const parent of ["ep_common", "ep_cousin"]) {
    if (parent !== "ep_common") f.parents.set(parent, "ep_common")
    f.parents.set(f.worker.principal, parent)
    for (const worker of [
      { agent: f.worker.principal, last_agent: null },
      { agent: null, last_agent: f.worker.principal },
    ]) {
      expect(independentReviewer(f.host, candidate, worker, [])).toBe(false)
      expect(independentReviewer(f.host, { ...candidate, id: "ep_unrelated" }, worker, [])).toBe(true)
    }
  }
})

test("P4 other roots of a prior worker's controller stay excluded across machines", () => {
  const f = fixture(null)
  const other = f.agent("ep_other", f.owner)
  const interim = f.human("mb_interim")
  f.call("obj_claim", { item: f.id }, f.worker)
  f.bindings.set(f.worker.principal, interim.principal)
  f.obj.controllerChanged(f.worker.principal)
  f.bindings.set(f.worker.principal, f.owner.principal)
  f.call("obj_claim", { item: f.id, release: true }, f.worker)
  f.change(required)
  f.deny(interim)
  f.deny(other)
  f.principals.get(other.principal)!.address = "local/second/other"
  f.deny(other)
})

test("P5 unrelated root can decide without gaining edit or close rights", () => {
  const f = fixture()
  f.set({ agent: f.worker.principal })
  const r = f.ask()
  refused(() => f.decide(r, f.peer), "scope_refused")
  expect(f.decide(r).state).toBe("approved")
  for (const set of [{ title: "other" }, { state: "done" }]) refused(() => f.set(set, f.id, f.root), "scope_refused")
  expect(f.close().state).toBe("done")
})

test("P6 only roots qualify and reviewer class is enforced", () => {
  const f = fixture()
  f.parents.set(f.root.principal, "ep_other")
  f.deny(f.root)
  f.parents.clear()
  f.ask()
  f.ask(f.peer)
  f.change({ ...required, reviewer: "human" })
  f.deny(f.root)
  f.change({ ...required, reviewer: "orchestrator" })
  f.deny(f.peer)
  expect(f.ask().reviewer).toBe(f.root.principal)
})

test("P7 independent human can approve, a second device cannot review its owner's work", () => {
  for (const reviewer of ["human", "either"] as const) {
    const f = fixture({ mode: "required", reviewer })
    f.set({ owner: f.owner.principal })
    f.deny({ ...f.owner })
    expect(f.decide(f.ask(f.peer), f.peer).state).toBe("approved")
  }
})

test("P8 authority in both directions excludes disjoint current and last workers", () => {
  const f = fixture()
  f.set({ agent: f.worker.principal })
  for (const release of [false, true]) {
    if (release) f.set({ agent: null })
    for (const pair of ["ep_root>ep_worker", "ep_worker>ep_root"]) {
      f.admins.add(pair)
      f.deny(f.root)
      f.ask(f.peer)
      f.ask(f.agent("ep_other", f.peer))
      f.admins.delete(pair)
    }
  }
})

test("P9 prior owners and three workers persist after retirement and rename, former trees do not", () => {
  const f = fixture(null)
  const second = f.human("mb_second")
  const third = f.human("mb_third")
  const a = f.agent("ep_a", second)
  const b = f.agent("ep_b", third)
  f.parents.set(a.principal, f.root.principal)
  f.set({ owner: f.owner.principal, agent: a.principal })
  f.call("obj_release", { agent: a.principal, to: "none" })
  f.set({ agent: b.principal })
  const other = f.human("mb_other")
  f.set({ owner: other.principal, agent: f.worker.principal })
  f.principals.delete(a.principal)
  f.bindings.delete(a.principal)
  f.principals.get(b.principal)!.name = "renamed"
  f.change(required)
  for (const who of [second, third, f.owner, other]) f.deny(who)
  expect(f.ask().state).toBe("requested")
})

test("P10 creator and requesters persist, edits, links and refused requests add nobody", () => {
  const f = fixture()
  f.set({ owner: null, agent: null })
  f.set({ title: "New", body: "Details" }, f.id, f.peer)
  f.link({}, f.peer)
  f.deny(f.peer, f.peer)
  const r = f.ask(f.peer, f.owner)
  f.deny(f.admin, f.owner)
  f.deny(f.worker)
  f.deny(f.owner)
  expect(f.list().reviews).toEqual([r])
  f.ask(f.root)
  f.deny(f.worker)
})

test("P11 direct, inherited and org roles, invisible work and read-only or system calls", () => {
  const f = fixture(required, "private")
  refused(() => f.list({}, f.peer), "not_found")
  f.member(f.peer, "guest")
  f.member(f.root)
  f.deny(f.root)
  refused(() => f.ask(f.root, f.peer), "scope_refused")
  f.member(f.peer)
  f.member(f.root, "guest")
  f.deny(f.root)
  f.member(f.root)
  const r = f.ask()
  refused(() => f.decide(r, { ...f.root, readOnly: true }), "unauthorized")
  refused(() => f.ask(f.root, { ...f.admin, readOnly: true }), "unauthorized")
  refused(() => f.ask(f.root, { ...f.admin, principal: "system" }), "scope_refused")
  f.member(f.worker, "member", true)
  const child = f.agent("ep_child", f.owner)
  f.parents.set(child.principal, f.worker.principal)
  f.deny(child)
  expect(f.list({}, child).reviews).toHaveLength(1)
  f.call("obj_space_update", { space: f.space.id, set: { access: "org_read" } })
  f.deny(f.owner)
  f.call("obj_space_update", { space: f.space.id, set: { access: "org_write" } })
  expect(f.ask(f.owner).state).toBe("requested")
})

test("P12 disqualification dismisses pending and approved rounds permanently", () => {
  for (const cause of ["role", "retired", "parent", "holder", "binding", "worker binding", "authority"]) {
    for (const approve of [false, true]) {
      const f = fixture(required, "private")
      for (const who of [f.peer, f.root, f.worker, f.owner]) f.member(who)
      f.set({ agent: f.worker.principal })
      const r = f.ask()
      if (approve) f.decide(r)
      const restore = () => {
        f.member(f.peer)
        f.principals.get(f.root.principal)!.address = "local/root"
        f.parents.clear()
        f.admins.clear()
        f.bindings.set(f.root.principal, f.peer.principal)
        f.bindings.set(f.worker.principal, f.owner.principal)
        if (cause === "holder") f.set({ owner: null })
      }
      if (cause === "role") f.member(f.peer, "guest")
      if (cause === "retired") f.principals.get(f.root.principal)!.address = null
      if (cause === "parent") f.parents.set(f.root.principal, f.worker.principal)
      if (cause === "holder") f.set({ owner: f.peer.principal })
      if (cause === "binding") {
        const other = f.human("mb_other")
        f.member(other)
        f.bindings.set(f.root.principal, other.principal)
      }
      if (cause === "worker binding") f.bindings.set(f.worker.principal, f.peer.principal)
      if (cause === "authority") f.admins.add("ep_root>ep_worker")
      if (cause !== "role" && cause !== "holder") f.identityChanged()
      if (approve) f.blocked()
      else refused(() => f.decide(r), "scope_refused", "review_stale")
      restore()
      expect(f.list().reviews[0]).toMatchObject({ state: "dismissed", dismissal: "ineligible", decision: approve ? "approved" : null })
      f.blocked()
      refused(() => f.decide(r), "scope_refused", "review_stale")
      if (cause === "worker binding") f.deny(f.peer)
    }
  }
})

test("outstanding rounds reconcile on startup and once per identity revision", () => {
  const f = fixture()
  f.ask()
  const controller = spyOn(f.host, "controller")
  f.get()
  expect(controller).not.toHaveBeenCalled()
  f.identityChanged()
  f.get()
  expect(controller).toHaveBeenCalled()
  controller.mockClear()
  f.get()
  expect(controller).not.toHaveBeenCalled()
  controller.mockRestore()
  f.parents.set(f.root.principal, f.worker.principal)
  const restarted = f.reopen()
  expect(restarted.call(f.admin, "obj_reviews", { item: f.id })).toMatchObject({ reviews: [{ dismissal: "ineligible" }] })
})

test("verdict and Done recheck placement without a revision change", () => {
  const f = fixture(required, "org_write", { agent: "ep_worker" })
  const pending = f.ask()
  const other = f.create({ agent: f.worker.principal })
  f.decide(f.ask(f.root, f.admin, other.id))
  f.parents.set(f.root.principal, f.worker.principal)
  refused(() => f.decide(pending), "scope_refused", "review_stale")
  refused(() => f.set({ state: "done" }, other.id), "scope_refused", "review_required")
  expect(f.get().review.latest.state).toBe("requested")
  expect(f.get(other.id).review.latest.state).toBe("approved")
  f.identityChanged()
  expect(f.get().review.latest.state).toBe("dismissed")
  expect(f.get(other.id).review.latest.state).toBe("dismissed")
})

function localBroker() {
  class Local extends RelayCore {
    revision() {
      return this.objHost().identityRevision!()
    }
  }
  const db = new Database(":memory:")
  const core = new Local(
    { all: <T>(q: string, ...p: (string | number | null)[]) => db.query(q).all(...p) as T[] },
    { hash: (v) => v, transaction: (fn) => db.transaction(fn)() },
  )
  core.migrate()
  return { db, core }
}

test("local identity revision tracks placement, authority and retirement across objective calls", () => {
  const { core } = localBroker()
  const tty = { kind: "human", tty: true } as const
  const changed = (action: () => void) => {
    const before = core.revision()
    action()
    expect(core.revision()).toBeGreaterThan(before)
  }
  const root = core.claim({ handle: "root", harness: "codex" }).endpoint
  changed(() => core.claim({ handle: "worker", harness: "codex" }))
  const before = core.revision()
  core.objCall(tty, "obj_space_create", { slug: "work", key: "WK" })
  core.objCall(tty, "obj_spaces", {})
  expect(core.revision()).toBe(before)
  changed(() => core.adopt(tty, { endpoint: "worker", parent: "root" }))
  changed(() => core.unlink(tty, { endpoint: "worker" }))
  changed(() => core.admin(tty, { action: "grant", subject: "worker", tree: "root" }))
  changed(() => core.admin(tty, { action: "revoke", subject: "worker", tree: "root" }))
  changed(() => core.setPolicy({ rules: [], groups: [{ name: "team", members: ["handle:worker"] }] }))
  changed(() => core.rename(tty, { endpoint: "worker", handle: "other" }))
  changed(() => core.setPolicy(null))
  core.disconnect(root.id)
  changed(() => core.rename(tty, { endpoint: "other", handle: "root", take_over: true }))
})

test("P13 administrators and stewards may review only independent work and cannot waive", () => {
  const f = fixture({ mode: "required", reviewer: "human" })
  f.member(f.peer, "admin")
  f.blocked()
  refused(() => f.set({ state: "done" }, f.id, f.peer), "scope_refused", "review_required")
  expect(f.decide(f.ask(f.peer), f.peer).state).toBe("approved")
  const other = f.create({}, f.peer)
  expect(f.decide(f.ask(f.admin, f.peer, other.id), f.admin).state).toBe("approved")
})

test("P14 allowlisted contact agents and humans remain unknown", () => {
  const f = fixture()
  for (const who of [f.peer, f.root]) {
    const foreign = `elsewhere/${who.principal}`
    f.principals.get(who.principal)!.address = foreign
    f.host.resolve = () => who.principal
    refused(() => f.ask(who), "not_found")
    refused(() => f.call("obj_review_request", { ...f.params(), reviewer: foreign }), "not_found")
    refused(() => f.change({ ...required, default_reviewer: foreign }), "not_found")
  }
  expect(f.list().reviews).toEqual([])
})

test("P15 local broker maps the human and its agents to one controller", () => {
  const { db, core } = localBroker()
  expect(core.objParts()).toContain("objectives.reviews")
  const root = core.claim({ handle: "root", harness: "codex" }).endpoint.id
  const call = (method: string, p: Params) => core.objCall({ kind: "human", tty: true }, method, p) as Params
  const space = call("obj_space_create", { slug: "work", key: "WK", access: "org_write", settings: { review: { ...required, default_reviewer: root } } }).id
  const events = call("obj_events", { space }).events as { summary: string }[]
  expect(events[0]!.summary).toContain("needs a second human")
  const item = call("obj_create", { space, kind: "issue", title: "Work", agent: root }).id
  const { material } = call("obj_reviews", { item })
  for (const reviewer of ["me", core.humanId(), root])
    refused(() => call("obj_review_request", { reviewer, item, if_version: 1, if_material: material, if_review: null }), "scope_refused", "review_ineligible")
  const close = () => call("obj_update", { item, set: { state: "done" } })
  refused(close, "scope_refused", "review_required")
  expect(db.query("SELECT review_contributors FROM obj_items").get()).toEqual({ review_contributors: JSON.stringify([core.humanId()]) })
  call("obj_space_update", { space, set: { settings: { review: none } }, reason: "Solo project" })
  expect(close().state).toBe("done")
})

test("P16 missing controller and unknown placement fail closed, legacy seed preserves known contributors", () => {
  const f = fixture()
  f.unknown.add(f.root.principal)
  f.deny(f.root)
  f.unknown.clear()
  const unbound = f.agent("ep_unbound", null)
  f.deny(unbound)
  f.set({ owner: f.owner.principal, agent: f.worker.principal })
  f.set({ agent: unbound.principal })
  const past = f.human("mb_past")
  f.db.query("UPDATE obj_items SET review_contributors = ?").run(JSON.stringify([past.principal]))
  f.parents.set(unbound.principal, f.root.principal)
  f.deny(f.root)
  f.parents.clear()
  f.deny(f.owner)
  f.ask()
  f.set({ owner: null, agent: null })
  f.principals.delete(f.worker.principal)
  f.deny(f.owner)
  f.deny(past)
  expect(f.get().review.latest.state).toBe("requested")
})

test("E2 replacement, send-back, pinned approval, use, paging and exact retries", () => {
  const f = fixture()
  f.set({ state: "in_review" })
  const before = f.get()
  const request = { ...f.params(), client_id: "r1", request_note: "Read this" }
  const first = f.call("obj_review_request", request)
  const r = f.ask()
  refused(() => f.decide(first.review), "scope_refused", "review_stale")
  refused(() => f.decide(r, f.root, { decision: "changes_requested" }), "invalid_params")
  expect(f.get()).toMatchObject({ version: before.version, updated_at: before.updated_at })
  expect(f.decide(r, f.root, { decision: "changes_requested", comment: "Add a test" })).toMatchObject({ state: "changes_requested", comment: "Add a test" })
  expect(f.requests).toHaveLength(0)
  expect(f.get()).toMatchObject({ version: before.version + 1, state: "in_progress" })
  f.blocked()
  const third = f.ask()
  f.set({ priority: 2 })
  const approved = f.decide(third, f.root, { client_id: "d3", comment: "OK" })
  f.set({ priority: 1 })
  expect(f.close().version).toBe(third.version + 3)
  const page = f.list({ limit: 2 })
  expect(page.reviews).toMatchObject([
    { ...approved, version: third.version, used_version: third.version + 3 },
    { ...r, state: "changes_requested", decision: "changes_requested", decided_at: approved.decided_at, comment: "Add a test" },
  ])
  expect(page.latest_id).toBe(third.id)
  expect(page.reviews[0]).not.toHaveProperty("reviewer_controller")
  expect(page.principals).toHaveProperty(f.root.principal)
  const rest = f.list({ cursor: page.cursor })
  expect(rest.cursor).toBeNull()
  expect(rest.reviews).toMatchObject([{ id: first.review.id, state: "dismissed", dismissal: "replaced", request_note: "Read this" }])
  refused(() => f.list({ item: f.create().id, cursor: page.cursor }), "invalid_params")
  f.set({ state: "todo" })
  f.blocked()
  expect(f.get().review.latest.used_version).toBe(third.version + 3)
  expect(f.call("obj_review_request", request)).toEqual(first)
  expect(f.decide(third, f.root, { client_id: "d3", comment: "OK" })).toEqual(approved)
  refused(() => f.call("obj_review_request", { ...request, request_note: "Different" }), "invalid_params")
  expect(f.list().reviews).toHaveLength(3)
  f.decide(f.ask())
  expect(f.close().state).toBe("done")
})

test("E2 failed replacement preserves approval and a successful replacement retains its verdict", () => {
  const f = fixture()
  const original = f.decide(f.ask(), f.root, { comment: "Approved as submitted" })
  const replace = f.params(f.peer)
  f.deny(f.owner, f.owner)
  expect(f.list().reviews).toEqual([original])
  const next = f.ask(f.owner, f.peer)
  f.deny(f.peer)
  refused(() => f.call("obj_review_request", replace), "scope_refused", "review_stale")
  expect(f.list().reviews).toMatchObject([next, { ...original, state: "dismissed", dismissal: "replaced", dismissed_at: next.requested_at }])
  f.blocked()
})

test("E2 send-back preserves assignment, skips waiting states and leaves unchanged work at its version", () => {
  const f = fixture()
  f.set({ state: "in_review", agent: f.worker.principal })
  const changes = (id: string) => f.decide(f.ask(f.peer, f.admin, id), f.peer, { decision: "changes_requested", comment: "Please revise" })
  const put = (fields: Params) => f.call("obj_put", { type: "state", space: f.space.id, ...fields })
  put({ id: "in_progress", needs_human: true })
  changes(f.id)
  expect(f.get()).toMatchObject({ state: "in_review", version: 2 })
  const other = put({ name: "Working", category: "started", needs_human: false })
  changes(f.id)
  expect(f.get()).toMatchObject({ state: other.id, version: 3, agent: f.worker.principal, owner: f.admin.principal })
  for (const kind of ["project", "initiative"]) {
    const row = f.create({ kind })
    changes(row.id)
    expect(f.get(row.id).status).toBe("in_progress")
  }
  expect(f.requests).toHaveLength(0)
  expect(f.db.query("SELECT * FROM obj_wakes").all()).toEqual([])
})

test("E2 guards, text limits, authority, replay visibility and note dependencies", () => {
  const f = fixture()
  const params = f.params(f.admin)
  const send = (p: Params) => f.call("obj_review_request", { ...params, ...p })
  for (const bad of [
    { if_version: "1" },
    { if_review: undefined },
    { if_material: "x" },
    { if_material: "A".repeat(64) },
    { generation: 1 },
    { request_note: " " },
  ])
    refused(() => send(bad), "invalid_params")
  refused(() => send({ if_version: 2 }), "conflict", undefined, { version: 1 })
  refused(() => send({ if_review: "rvw_missing" }), "scope_refused", "review_stale")
  refused(() => send({ request_note: "é".repeat(8193) }), "too_large")
  refused(() => send({ request_note: "scp_t_secret" }), "secret_refused")
  f.link()
  refused(() => send({}), "scope_refused", "review_stale")
  const other = f.call("obj_space_create", { slug: "private", key: "PV" })
  const hidden = f.create({ space: other.id }).id
  const r = f.call("obj_review_request", { ...f.params(), request_note: hidden }).review
  refused(() => f.decide(r, f.root, { review: "rvw_unknown" }), "not_found")
  refused(() => f.decide(r, f.root, { item: f.create().id }), "not_found")
  refused(() => f.decide(r, f.root, { comment: "scp_t_secret" }), "secret_refused")
  refused(() => f.decide(r, f.root, { comment: "🧪".repeat(4097) }), "too_large")
  refused(() => f.decide(r, f.root, { reviewer: f.peer.principal }), "invalid_params")
  refused(() => f.list({ client_id: "read" }), "invalid_params")
  const decide = () => f.decide(r, f.root, { client_id: "decide", comment: hidden })
  const result = decide()
  f.set({ title: "Changed" })
  expect(decide()).toEqual(result)
  f.call("obj_space_update", { space: f.space.id, set: { access: "private" } })
  refused(decide, "not_found")
})

test("E3 material changes dismiss each pending or approved round once, even after revert", () => {
  for (const approve of [false, true]) {
    const f = fixture()
    function edit(change: () => void, revert: () => void) {
      const r = f.ask()
      if (approve) f.decide(r)
      change()
      const latest = f.list().reviews[0]
      expect(latest).toMatchObject({ id: r.id, state: "dismissed", dismissal: "material_changed", decision: approve ? "approved" : null })
      expect(f.get().review.material).not.toBe(r.material)
      f.clock.now += 1000
      revert()
      expect(f.list().reviews[0]).toEqual(latest)
      f.blocked()
    }
    const remove = (id: string) => f.call("obj_rm", { type: "link", id })
    edit(
      () => f.set({ title: "Next" }),
      () => f.set({ title: "Work" }),
    )
    edit(
      () => f.set({ body: "More" }),
      () => f.set({ body: "" }),
    )
    let link = ""
    edit(
      () => {
        link = f.link().id
      },
      () => remove(link),
    )
    edit(
      () => f.link(),
      () => f.link(),
    )
    edit(
      () => f.link({ meta: { sha: "2" } }),
      () => f.link(),
    )
    edit(
      () => f.link({ meta: {} }),
      () => f.link(),
    )
    edit(
      () => f.link({ kind: "doc" }),
      () => f.link(),
    )
    edit(
      () => f.call("obj_put", { type: "link", id: link, archived: true }),
      () => f.link(),
    )
    edit(
      () => remove(link),
      () => f.link(),
    )
    let child = ""
    edit(
      () => {
        child = f.create({ parent: f.id }).id
      },
      () => f.set({ parent: null }, child),
    )
    edit(
      () => f.set({ parent: f.id }, child),
      () => f.set({ state: "canceled" }, child),
    )
    edit(
      () => f.set({ state: "todo" }, child),
      () => f.set({ state: "canceled", archived: true }, child),
    )
    edit(
      () => f.set({ archived: false }, child),
      () => f.set({ archived: true }, child),
    )
  }
})

test("E3 administrative edits preserve pending and approved rounds across version drift", () => {
  const f = fixture()
  const space = f.space.id
  const project = f.create({ kind: "project" })
  f.set({ parent: project.id })
  const milestone = f.call("obj_put", { type: "milestone", name: "Release", item: project.id }).id
  const label = f.call("obj_put", { type: "label", space, name: "Feature", color: "#123456" }).id
  f.call("obj_space_update", { space, set: { cycles: { weeks: 1, starts_on: "2026-12-07" } } })
  const cycle = f.call("obj_records", { type: "cycle", space }).records[0].id
  f.link()
  const r = f.ask()
  const parent = f.ask(f.root, f.admin, project.id)
  for (const approve of [false, true]) {
    if (approve) {
      f.decide(r)
      f.decide(parent)
    }
    f.set({ start_on: approve ? null : "2027-01-01", target_on: approve ? null : "2027-02-01" }, project.id)
    expect(f.get(project.id).review.latest.state).toBe(approve ? "approved" : "requested")
    for (const set of [
      { priority: approve ? 2 : 3 },
      { labels: approve ? [] : [label] },
      { estimate: approve ? 3 : 8 },
      { due: approve ? null : "2027-02-02" },
      { owner: approve ? null : f.owner.principal },
      { agent: approve ? null : f.worker.principal },
      { cycle: approve ? null : cycle },
      { milestone: approve ? null : milestone },
      { state: approve ? "in_review" : "in_progress" },
    ])
      f.set(set)
    f.call("obj_put", { type: "comment", item: f.id, body: "Discussion" })
    f.call("obj_subscribe", { item: f.id, on: approve })
    f.link({ title: "Refresh", meta: { ...pr.meta, checks: approve ? "red" : "green", state: "open" } })
    expect(f.get().review).toMatchObject({ material: r.material, latest: { id: r.id, version: r.version, state: approve ? "approved" : "requested" } })
  }
  expect(f.close().state).toBe("done")
  f.link({ meta: { ...pr.meta, checks: "ok" } })
  expect(f.get().review.material).toBe(r.material)
})

test("E3 child epoch counts combined move and reopen once, even with review off", () => {
  const f = fixture(null)
  const parent = f.create()
  const child = f.create({ parent: f.id })
  const epoch = (id = f.id) => (f.db.query("SELECT child_epoch FROM obj_items WHERE id = ?").get(id) as { child_epoch: number }).child_epoch
  expect(epoch()).toBe(1)
  const first = f.get()
  f.create({ parent: child.id })
  f.set({ title: "Child", state: "done" }, child.id)
  f.set({ state: "todo", parent: parent.id }, child.id)
  expect(epoch(parent.id)).toBe(1)
  expect(f.get()).toMatchObject({ version: first.version, updated_at: first.updated_at, review: first.review })
  f.set({ state: "done" }, child.id)
  f.set({ state: "backlog" }, child.id)
  expect(epoch(parent.id)).toBe(2)
  f.set({ state: "canceled", archived: true }, child.id)
  expect(epoch(parent.id)).toBe(2)
  f.set({ archived: false, state: "in_progress" }, child.id)
  expect(epoch(parent.id)).toBe(3)
})

test("Done gate covers all item kinds, creation, custom states, mixed patches and cancellation", () => {
  const f = fixture()
  const custom = f.call("obj_put", { space: f.space.id, type: "state", name: "Shipped", category: "completed", needs_human: true })
  for (const fields of [{ kind: "issue" }, { kind: "issue", parent: f.id }, { kind: "project" }, { kind: "initiative" }]) {
    const item = f.create(fields)
    const close = fields.kind === "issue" ? { state: "done" } : { status: "completed" }
    refused(() => f.set(close, item.id), "scope_refused", "review_required")
    refused(() => f.create({ ...fields, ...close }), "scope_refused", "review_required")
    refused(() => f.set({ ...close, title: item.title }, item.id), "invalid_params")
    expect(f.get(item.id).version).toBe(1)
    f.decide(f.ask(f.root, f.admin, item.id))
    refused(() => f.set({ ...close, priority: 1 }, item.id), "invalid_params")
    expect(f.set(close, item.id).version).toBe(2)
    expect(f.get(item.id).review.latest.used_version).toBe(2)
  }
  refused(() => f.set({ state: custom.id }), "scope_refused", "review_required")
  f.decide(f.ask())
  f.set({ state: "canceled" })
  expect(f.list().reviews[0].dismissal).toBe("canceled")
  refused(() => f.ask(), "invalid_params")
  f.blocked()
  f.set({ state: "todo" })
  f.blocked()
})

test("Done gate batches check each operation and roll back rounds, events, references and parent effects", () => {
  const f = fixture()
  const r = f.ask()
  const decide = { method: "obj_review_decide", params: { item: f.id, review: r.id, decision: "approved" } }
  const batch = (ops: Params[], as = f.admin) => f.call("obj_batch", { ops }, as)
  expect(batch([decide], f.root).results[0].review.state).toBe("approved")
  const before = f.get()
  const emitted = f.emittedSeqs.length
  const events = () => f.call("obj_events", { space: f.space.id }).events
  const initial = events()
  refused(
    () =>
      batch([
        { method: "obj_create", params: { parent: f.id, title: "Child", kind: "issue" } },
        { method: "obj_put", params: { item: "$0", type: "comment", body: "Comment" } },
        { method: "obj_update", params: { item: "$0", set: { state: "done" } } },
      ]),
    "scope_refused",
    "review_required",
    { op: 2 },
  )
  expect(f.get()).toEqual(before)
  expect(f.emittedSeqs.length).toBe(emitted)
  expect(events()).toEqual(initial)
  expect(f.call("obj_items", {}).items).toHaveLength(1)
  refused(
    () =>
      batch([
        { method: "obj_put", params: { type: "link", item: f.id, ...pr } },
        { method: "obj_update", params: { item: f.id, set: { state: "done" } } },
      ]),
    "scope_refused",
    "review_required",
    { op: 1 },
  )
  expect(f.get()).toEqual(before)
  const request = { method: "obj_review_request", params: f.params() }
  refused(() => batch([request, request]), "scope_refused", "review_stale", { op: 1 })
  expect(f.list().reviews).toHaveLength(1)
  expect(f.close().state).toBe("done")
})

test("gate off leaves ordinary closes unchanged and legacy reads omit review data", () => {
  for (const policy of [null, none]) {
    const f = fixture(policy)
    expect(f.call("obj_get", { item: f.id })).not.toHaveProperty("review")
    expect(f.call("obj_items", {}).items[0]).not.toHaveProperty("review")
    expect(f.call("obj_spaces", {}).spaces[0].settings).not.toHaveProperty("review")
    expect(f.get().review).toMatchObject({ mode: "none", latest: null })
    expect(f.call("obj_spaces", { reviews: true }).spaces[0].settings.review).toEqual(none)
    refused(() => f.ask(), "invalid_params")
    expect(f.set({ title: "Finished", state: "done" }).state).toBe("done")
    expect(f.create({ state: "done" }).state).toBe("done")
  }
})

test("policy shape, admin, default eligibility, standalone reason and batch restrictions", () => {
  const f = fixture(null)
  const space = f.space.id
  const set = { settings: { review: required } }
  const update = (p: Params) => f.call("obj_space_update", { space, set, ...p })
  for (const bad of [
    null,
    [],
    {},
    { mode: "required" },
    { ...required, reviewer: "agent" },
    { ...required, unknown: true },
    { ...none, reviewer: "human" },
    { ...none, default_reviewer: "me" },
    ...[null, [], "", "contact:remote", {}].map((default_reviewer) => ({ ...required, default_reviewer })),
  ])
    refused(() => f.change(bad), "invalid_params")
  for (const reason of [undefined, "", "   ", 1]) refused(() => update({ reason }), "invalid_params")
  refused(() => update({ reason: "é".repeat(513) }), "too_large")
  refused(() => update({ reason: "scp_t_secret" }), "secret_refused")
  refused(() => update({ reason: "Why", set: { ...set, name: "Mix" } }), "invalid_params")
  refused(() => update({ reason: "Why", set: { settings: { ...set.settings, fleet: false } } }), "invalid_params")
  refused(() => f.change(required, f.peer), "scope_refused")
  f.member(f.root, "admin")
  refused(() => f.change(required, f.root), "scope_refused")
  const create = { key: "MORE", slug: "more", ...set }
  refused(() => f.call("obj_space_create", create, f.root), "scope_refused")
  for (const op of [
    { method: "obj_space_create", params: create },
    { method: "obj_space_update", params: { space, set, reason: "Why" } },
  ])
    refused(() => f.call("obj_batch", { ops: [op] }), "invalid_params", undefined, { op: 0 })
  refused(() => f.change({ ...required, default_reviewer: "missing" }), "not_found")
  refused(() => f.change({ ...required, reviewer: "human", default_reviewer: f.root.principal }), "scope_refused", "review_ineligible")
  refused(
    () => f.call("obj_space_create", { ...create, settings: { review: { ...required, default_reviewer: f.peer.principal } } }),
    "scope_refused",
    "review_ineligible",
  )
  const initial = f.call("obj_space_create", { ...create, settings: { review: { ...required, default_reviewer: "me" } } }, f.peer)
  expect(initial.settings.review.default_reviewer).toBe(f.peer.principal)
})

test("policy audit, no-op, replay, omission, default replacement and generations", () => {
  const f = fixture(required)
  const space = f.space.id
  const events = () => f.call("obj_events", { space }).events.filter((e: { type: string }) => e.type === "space")
  expect(events()[0].changes.review).toEqual({ from: none, to: required })
  const r = f.ask()
  expect(r.generation).toBe(1)
  const next = { ...required, default_reviewer: "me" }
  const resolved = { ...required, default_reviewer: f.admin.principal }
  const params = { space, set: { settings: { review: next } }, reason: "Default reviewer", client_id: "policy" }
  const change = () => f.call("obj_space_update", params)
  expect(change().settings.review).toEqual(resolved)
  expect(change().settings.review).toEqual(resolved)
  f.change(next)
  expect(events()).toHaveLength(2)
  expect(events()[1]).toMatchObject({ actor: f.admin.principal, changes: { review: { from: required, to: resolved }, reason: { to: params.reason } } })
  expect(f.call("obj_space_update", { space, set: { settings: { fleet: false } } }).settings).not.toHaveProperty("review")
  expect(f.call("obj_spaces", { space, reviews: true }).spaces[0].settings.review).toEqual(resolved)
  f.decide(r)
  expect(f.change(required).settings.review).toEqual(required)
  expect(f.list().reviews[0]).toMatchObject({ generation: 1, state: "approved" })
  f.change({ ...required, reviewer: "orchestrator" })
  expect(f.list().reviews[0]).toMatchObject({ state: "dismissed", dismissal: "policy_changed", decision: "approved" })
  expect(f.ask().generation).toBe(2)
  f.change(none)
  expect(f.list().reviews[0].dismissal).toBe("policy_changed")
  f.change(required)
  expect(f.ask().generation).toBe(4)
})

test("review queries match exact principals, latest state, nulls and consumed rounds", () => {
  const f = fixture()
  const items = (filter: unknown, as = f.admin) => f.call("obj_items", { filter, reviews: true }, as)
  expect(items("review:none reviewer:null").items).toHaveLength(1)
  expect(items("has:reviewer").items).toHaveLength(0)
  expect(items("-reviewer:me").items).toHaveLength(1)
  expect(items({ field: "reviewer", op: "null" }).items).toHaveLength(1)
  const r = f.ask()
  const page = items("review:requested reviewer:me", f.root)
  expect(page.items[0].review).toEqual(f.get().review)
  expect(page.items[0].review.latest).toEqual({
    id: r.id,
    state: "requested",
    material: r.material,
    reviewer: r.reviewer,
    requested_by: r.requested_by,
    version: 1,
    used_version: null,
  })
  expect(page.principals[f.root.principal].kind).toBe("agent")
  expect(items("reviewer:me", f.peer).items).toHaveLength(0)
  expect(items("-review:approved,dismissed has:reviewer").items).toHaveLength(1)
  expect(items({ field: "reviewer", op: "in", value: [null, f.root.principal] }).items).toHaveLength(1)
  expect(items({ field: "reviewer", op: "nin", value: [null, f.root.principal] }).items).toHaveLength(0)
  expect(items({ field: "review", op: "neq", value: "requested" }).items).toHaveLength(0)
  refused(() => items("review:pending"), "invalid_params")
  refused(() => items({ field: "reviewer", op: "lt", value: "me" }), "invalid_params")
  expect(f.call("obj_context", { item: f.id, reviews: true }).item.review).toEqual(f.get().review)
  f.decide(r)
  f.close()
  expect(items("review:approved").items).toHaveLength(1)
  f.set({ state: "todo" })
  expect(items("review:none reviewer:null").items[0].review.latest.used_version).toBe(2)
  expect(items("review:approved").items).toHaveLength(0)
})

test("review pages read live links once and match each item summary", () => {
  const f = fixture()
  f.link()
  f.link({ url: "https://example.invalid/docs", kind: "doc" })
  f.ask()
  const other = f.create()
  f.link({ item: other.id, meta: { sha: "2".repeat(40) } })
  const empty = f.create()
  f.call("obj_rm", { type: "link", id: f.link({ item: empty.id }).id })
  const queries = spyOn(f.db, "query")
  const page = f.call("obj_items", { reviews: true })
  const reads = queries.mock.calls.filter(([sql]) => /FROM obj_links/i.test(sql))
  const latest = queries.mock.calls.filter(([sql]) => /FROM obj_review_items/i.test(sql))
  queries.mockRestore()
  expect(page.items).toHaveLength(3)
  for (const item of page.items) {
    const single = f.get(item.id)
    expect(item.review).toEqual(single.review)
    expect(item.links_count).toBe(single.links_count)
  }
  expect(reads).toHaveLength(1)
  expect(latest).toHaveLength(1)
})

test("an unbound writer resumes only after the last required policy is disabled", () => {
  const f = fixture()
  f.change(none)
  const writer = f.reopen({ ...f.host, reviews: false })
  const close = () => writer.call(f.admin, "obj_update", { item: f.id, set: { state: "done" } })
  expect(close()).toMatchObject({ state: "done" })
  f.call("obj_space_create", { slug: "other", key: "OT", settings: { review: required } })
  refused(() => writer.call(f.admin, "obj_update", { item: f.id, set: { state: "todo" } }), "unavailable")
})

test("migration is additive and idempotent and unbound hosts refuse gated writes", () => {
  const f = fixture(null)
  const before = f.get()
  f.db.exec(
    "ALTER TABLE obj_items DROP COLUMN review_contributors; ALTER TABLE obj_items DROP COLUMN child_epoch; DROP TABLE obj_review_items; DROP TABLE obj_review_policy; DROP TABLE obj_reviews",
  )
  f.obj.migrate()
  f.obj.migrate()
  expect(f.db.query("SELECT review_contributors, child_epoch FROM obj_items").get()).toEqual({ review_contributors: "[]", child_epoch: 0 })
  expect(f.get()).toEqual(before)
  f.change(required)
  expect(f.ask().generation).toBe(1)
  f.host.reviews = false
  refused(() => f.list(), "method_not_found")
  refused(() => f.get(), "invalid_params")
  refused(() => f.call("obj_items", { filter: "review:none" }), "invalid_params")
  refused(f.close, "unavailable")
})
