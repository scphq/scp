import { Database } from "bun:sqlite"
import { expect, spyOn, test } from "bun:test"
import { RelayCore } from "./core"
import { LocalObjectivesProvider, OBJ_PARTS } from "./obj-provider"
import { dismissalCause, independentReviewer, reviewMaterial } from "./obj-review"
import type { ObjCaller, ObjReview, ObjReviewPolicy } from "./obj-types"
import { world } from "./objectives.test-helpers"
import { RelayError } from "./protocol"

type Params = Record<string, unknown>
const unidentified = "A contributor to this item could not be identified, so it cannot be approved. Open a new item for this work."
const unidentifiedRequester = "The requester could not be identified, so this request cannot be made."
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
  w.host.descendants = () => null
  w.host.reviewPass = (_, check) => check()
  w.host.humanCount = () => [...w.principals.values()].filter((p) => p.kind === "human" || p.kind === "member").length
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

test("dismissal precedence preserves the first cause when several apply", () => {
  const no = () => false
  const yes = () => true
  expect(dismissalCause(true, true, "canceled", no, yes)).toBe("policy_changed")
  expect(dismissalCause(false, true, "canceled", no, yes)).toBe("space_archived")
  expect(dismissalCause(false, false, "canceled", no, yes)).toBe("canceled")
  expect(dismissalCause(false, false, "started", no, yes)).toBe("ineligible")
  expect(dismissalCause(false, false, "started", yes, yes)).toBe("material_changed")
  expect(dismissalCause(false, false, "started", yes, no)).toBeNull()
})

test("controller transfers leave dismissal publication to the enclosing transaction", () => {
  const f = fixture(required, "org_write", { agent: "ep_worker" })
  f.host.descendants = () => []
  f.decide(f.ask())
  const mark = f.emittedSeqs.length
  const change = () => f.obj.controllerChanged(f.worker.principal)
  f.bindings.set(f.worker.principal, f.peer.principal)
  expect(() =>
    f.db.transaction(() => {
      change()
      throw new Error("rollback")
    })(),
  ).toThrow("rollback")
  f.bindings.set(f.worker.principal, f.owner.principal)
  expect(f.emittedSeqs).toHaveLength(mark)
  expect(f.get().review.latest.state).toBe("approved")
  f.bindings.set(f.worker.principal, f.peer.principal)
  const events = f.db.transaction(change)()
  expect(events).toMatchObject([{ item: f.id, event: { actor: "system", changes: { review: { to: { dismissal: "ineligible" } } } } }])
  expect(f.emittedSeqs).toHaveLength(mark)
  f.blocked()
})

test("unknown descendants trigger a full sweep for changes above the worker", () => {
  const f = fixture(required, "org_write", { agent: "ep_worker" })
  const parent = f.agent("ep_parent", f.owner)
  f.parents.set(f.worker.principal, parent.principal)
  f.host.descendants = () => null
  f.decide(f.ask())
  f.parents.set(parent.principal, f.root.principal)
  f.identityChanged()
  const events = f.db.transaction(() => f.obj.identityChanged([parent.principal]))()
  expect(events).toMatchObject([{ item: f.id, event: { changes: { review: { to: { dismissal: "ineligible" } } } } }])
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

function localBroker(db = new Database(":memory:")) {
  class Local extends RelayCore {
    reviewer?: string
    checks = 0
    protected override objHost() {
      const host = super.objHost()
      const { principal, controller } = host
      host.principal = (id) => (id === "mb_peer" ? { id, kind: "member", name: "peer", address: "local/peer" } : principal(id))
      host.controller = (id) => {
        this.checks++
        return id === this.reviewer || id === "mb_peer" ? "mb_peer" : controller!(id)
      }
      return host
    }

    rollback(fn: () => void) {
      this.tx(() => {
        fn()
        throw new Error("rollback")
      })
    }

    revision() {
      return this.objHost().identityRevision!()
    }
  }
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
  const initial = core.revision()
  core.group(tty, { action: "create", name: "runtime" })
  core.group(tty, { action: "add", name: "runtime", endpoint: "worker" })
  core.group(tty, { action: "remove", name: "runtime", endpoint: "worker" })
  core.setPolicy({ rules: [], groups: [{ name: "team", members: ["handle:worker"] }] })
  expect(core.revision()).toBe(initial)
  changed(() => core.admin(tty, { action: "grant", subject: "root", group: "team" }))
  changed(() => core.rename(tty, { endpoint: "worker", handle: "other" }))
  changed(() => core.setPolicy({ rules: [], groups: [{ name: "team", members: ["handle:other"] }] }))
  changed(() => core.setPolicy(null))
  core.disconnect(root.id)
  changed(() => core.rename(tty, { endpoint: "other", handle: "root", take_over: true }))
})

function localRounds() {
  const { core, db } = localBroker()
  const tty = { kind: "human", tty: true } as const
  const claim = (handle: string) => core.claim({ handle, harness: "codex" }).endpoint.id
  const reviewer = claim("reviewer")
  core.reviewer = reviewer
  const agent = claim("worker")
  claim("other")
  claim("parent")
  const call = (method: string, p: Params) => core.objCall(tty, method, p) as Params
  const space = call("obj_space_create", { slug: "work", key: "WK", access: "org_write", settings: { review: required } }).id
  const approve = (worker = agent) => {
    const item = call("obj_create", { space, kind: "issue", title: "Work", agent: worker }).id
    const { material } = call("obj_reviews", { item })
    const round = call("obj_review_request", { item, reviewer, if_review: null, if_material: material, if_version: 1 }).review as ObjReview
    core.objCallAs({ principal: reviewer, kind: "agent", steward: false }, "obj_review_decide", { item, review: round.id, decision: "approved" })
    return item
  }
  const item = approve()
  core.takeObjOutbox()
  return { core, db, tty, item, call, approve, claim }
}

test("a failed review reconciliation restores the policy, group bindings and approval", () => {
  const { core, tty, item, call } = localRounds()
  core.setPolicy({ rules: [{ match: "handle:worker", send_to: ["group:late"] }], groups: [{ name: "team", members: ["handle:other"] }] })
  core.group(tty, { action: "create", name: "late" })
  core.group(tty, { action: "add", name: "late", endpoint: "other" })
  core.admin(tty, { action: "grant", subject: "reviewer", group: "team" })
  const revision = core.revision()
  const load = () => core.setPolicy({ rules: [], groups: [{ name: "team", members: ["handle:worker"] }] })
  const reconcile = core.objectives.identityChanged.bind(core.objectives)
  const failure = spyOn(core.objectives, "identityChanged").mockImplementationOnce((ids) => {
    reconcile(ids)
    throw new Error("review failed")
  })
  expect(load).toThrow("review failed")
  failure.mockRestore()
  expect(core.checkPolicy("worker", "other")).not.toBeNull()
  expect(core.revision()).toBe(revision)
  expect(core.takeObjOutbox().events).toEqual([])
  expect(call("obj_reviews", { item }).reviews).toMatchObject([{ state: "approved" }])
  load()
  expect(core.checkPolicy("worker", "other")).toBeNull()
  expect(call("obj_reviews", { item }).reviews).toMatchObject([{ state: "dismissed", dismissal: "ineligible" }])
})

test("temporary authority between calls permanently dismisses an approval in the host transaction", () => {
  for (const kind of ["tree", "group", "indirect", "policy", "descendant", "last_agent"]) {
    const { core, tty, item, call } = localRounds()
    if (kind === "tree") {
      const grant = () => core.admin(tty, { action: "grant", subject: "reviewer", tree: "worker" })
      expect(() => core.rollback(grant)).toThrow("rollback")
      expect(core.takeObjOutbox().events).toEqual([])
      expect(call("obj_get", { item, reviews: true }).review).toMatchObject({ latest: { state: "approved" } })
      grant()
      core.admin(tty, { action: "revoke", subject: "reviewer", tree: "worker" })
    } else if (kind === "group" || kind === "indirect" || kind === "policy") {
      const policy = (name: string) => core.setPolicy({ rules: [], groups: [{ name: "team", members: [`handle:${name}`] }] })
      const name = kind === "indirect" ? "helpers" : "team"
      if (kind === "policy") policy("other")
      else core.group(tty, { action: "create", name })
      if (kind === "indirect") core.setPolicy({ rules: [], groups: [{ name: "team", members: ["group:helpers"] }] })
      core.admin(tty, { action: "grant", subject: "reviewer", group: "team" })
      if (kind !== "policy") {
        core.group(tty, { action: "add", name, endpoint: "worker" })
        core.group(tty, { action: "remove", name, endpoint: "worker" })
      } else {
        policy("worker")
        policy("other")
      }
    } else {
      core.adopt(tty, { endpoint: "worker", parent: "parent" })
      if (kind === "last_agent") call("obj_release", { agent: "worker", to: "none" })
      core.adopt(tty, { endpoint: "parent", parent: "reviewer" })
      core.unlink(tty, { endpoint: "parent" })
    }
    expect(core.takeObjOutbox().events.filter((e) => e.event.changes?.review)).toMatchObject([
      { item, event: { actor: "system", changes: { review: { to: { dismissal: "ineligible" } } } } },
    ])
    refused(() => call("obj_update", { item, set: { state: "done" } }), "scope_refused", "review_required")
    expect(call("obj_reviews", { item }).reviews).toMatchObject([{ decision: "approved", state: "dismissed", dismissal: "ineligible" }])
  }
})

test("identity reconciliation skips unrelated rounds and bounds SQL per page", () => {
  const { core, db, tty, item, call, approve, claim } = localRounds()
  const measure = (subject: string) => {
    core.checks = 0
    const queries = spyOn(db, "query")
    core.admin(tty, { action: "grant", subject, tree: "parent" })
    const during = core.checks
    const count = queries.mock.calls.length
    const reads = queries.mock.calls.filter(([q]) => /FROM obj_(?:spaces|members|items|review_policy)\b/i.test(q)).length
    queries.mockRestore()
    call("obj_get", { item })
    expect(core.checks).toBe(during)
    core.admin(tty, { action: "revoke", subject, tree: "parent" })
    return { during, count, reads }
  }
  const single = measure("reviewer")
  expect(single.during).toBeGreaterThan(0)
  for (let i = 1; i < 40; i++) approve(claim(`worker-${i}`))
  expect(measure("other").during).toBe(0)
  const many = measure("reviewer")
  expect(many.reads).toBe(single.reads)
  expect(many.count).toBeLessThanOrEqual(single.count + 2)
})

test("local provider advertises exactly the engine's review support", () => {
  const { core } = localBroker()
  expect(new LocalObjectivesProvider(core.objectives).capabilities()).toEqual(core.objParts())
  const f = fixture()
  expect(new LocalObjectivesProvider(f.reopen({ ...f.host, reviews: false })).capabilities()).toEqual(OBJ_PARTS)
  expect(new LocalObjectivesProvider(world().obj).capabilities()).toEqual(OBJ_PARTS)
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

test("P16 an unbound requester cannot replace an independent review or add a contributor", () => {
  const f = fixture(required, "org_write", { agent: "ep_worker" })
  const requester = f.agent("ep_unbound", null)
  f.parents.set(f.worker.principal, requester.principal)
  const round = f.ask(f.peer)
  const before = f.list()
  const events = f.emittedSeqs.length
  expect(() => f.ask(f.root, requester)).toThrow(
    expect.objectContaining({
      code: "scope_refused",
      detail: { reason: "review_ineligible" },
      message: unidentifiedRequester,
    }),
  )
  expect(f.list()).toEqual(before)
  expect(f.emittedSeqs).toHaveLength(events)
  expect(f.db.query("SELECT review_contributors FROM obj_items").get()).toEqual({
    review_contributors: JSON.stringify([f.admin.principal, f.owner.principal]),
  })
  expect(f.decide(round, f.peer).state).toBe("approved")
  expect(f.decide(f.ask()).state).toBe("approved")
  expect(f.close().state).toBe("done")
})

test("P16 a worker with a lost binding blocks its own request, a new assignment blocks the item", () => {
  const f = fixture(required, "org_write", { agent: "ep_worker" })
  f.bindings.set(f.worker.principal, null)
  const refusal = { code: "scope_refused", detail: { reason: "review_ineligible" } }
  expect(() => f.ask(f.peer, f.worker)).toThrow(expect.objectContaining({ ...refusal, message: unidentifiedRequester }))
  f.set({ agent: null })
  f.set({ agent: f.worker.principal })
  expect(() => f.ask(f.peer)).toThrow(expect.objectContaining({ ...refusal, message: unidentified }))
  expect(f.list().reviews).toEqual([])
})

test("P16 an unknown contribution survives release and rebinding with review off", () => {
  const f = fixture(null)
  const worker = f.agent("ep_unbound", null)
  const assigned = f.set({ agent: worker.principal })
  expect(assigned).not.toHaveProperty("review_contributors")
  expect(assigned).not.toHaveProperty("review")
  f.set({ agent: null })
  f.bindings.set(worker.principal, f.owner.principal)
  expect(f.close()).toMatchObject({ state: "done", state_category: "completed" })
  expect(f.get().review).toMatchObject({ mode: "none", latest: null })
  expect(f.db.query("SELECT review_contributors FROM obj_items").get()).toEqual({
    review_contributors: JSON.stringify([f.admin.principal, "!unknown-controller"]),
  })
  f.set({ state: "todo" })
  f.change(required)
  f.deny(f.peer)
  f.deny(f.root)
})

test("P16 an unidentifiable creator or new holder blocks even an independent human", () => {
  const f = fixture()
  const unbound = f.agent("ep_unbound", null)
  const created = f.create({ owner: null, agent: null }, unbound)
  const initial = f.create({ agent: unbound.principal })
  f.set({ agent: unbound.principal })
  for (const id of [created.id, initial.id, f.id]) {
    const row = f.db.query("SELECT review_contributors FROM obj_items WHERE id = ?").get(id) as { review_contributors: string }
    expect(JSON.parse(row.review_contributors)).toContain("!unknown-controller")
    expect(() => f.ask(f.peer, f.admin, id)).toThrow(
      expect.objectContaining({ code: "scope_refused", detail: { reason: "review_ineligible" }, message: unidentified }),
    )
  }
})

test("P16 hand-back by an unidentified requester keeps the release and asks for a reviewer", () => {
  const f = fixture(required, "org_write", { agent: "ep_worker" })
  f.change({ ...required, default_reviewer: f.root.principal })
  f.bindings.set(f.worker.principal, null)
  const batch = () => f.call("obj_batch", { ops: handback(f), client_id: "return" }, f.worker)
  const result = batch()
  const body = "Here is the work\n\nA reviewer must be named."
  expect(result.results[0].body).toBe(body)
  expect(f.call("obj_records", { type: "comment", item: f.id }).records[0].body).toBe(body)
  expect(batch()).toEqual(result)
  expect(f.get()).toMatchObject({ state: "in_review", agent: null })
  expect(f.list().reviews).toEqual([])
  expect(f.decide(f.ask()).state).toBe("approved")
})

test("P16 hand-back keeps the release and explains why no reviewer qualifies", () => {
  const f = fixture()
  f.change({ ...required, default_reviewer: f.root.principal })
  f.set({ agent: f.agent("ep_unbound", null).principal })
  f.set({ agent: f.worker.principal })
  const batch = () => f.call("obj_batch", { ops: handback(f), client_id: "return" }, f.worker)
  const result = batch()
  expect(result.results[0].body).toBe(`Here is the work\n\n${unidentified}`)
  expect(batch()).toEqual(result)
  expect(f.get()).toMatchObject({ state: "in_review", agent: null })
  expect(f.list().reviews).toEqual([])
})

test("P16 binding loss preserves an unused approval through reconciliation and Done", () => {
  const f = fixture(required, "org_write", { agent: "ep_worker" })
  const approved = f.decide(f.ask(f.peer), f.peer)
  f.bindings.set(f.worker.principal, null)
  f.obj.controllerChanged(f.worker.principal)
  f.identityChanged()
  expect(f.list().reviews).toEqual([approved])
  expect(f.db.query("SELECT review_contributors FROM obj_items").get()).toEqual({
    review_contributors: JSON.stringify([f.admin.principal, f.owner.principal]),
  })
  expect(f.close().state).toBe("done")
})

test("P16 a new proven binding excludes both controllers but leaves an independent human eligible", () => {
  const f = fixture(required, "org_write", { agent: "ep_worker" })
  for (const controller of [null, f.peer.principal]) {
    f.bindings.set(f.worker.principal, controller)
    f.obj.controllerChanged(f.worker.principal)
  }
  for (const reviewer of [f.owner, f.peer]) expect(() => f.ask(reviewer)).toThrow("Reviewer is ineligible")
  const fourth = f.human("mb_fourth")
  expect(f.decide(f.ask(fourth), fourth).state).toBe("approved")
})

for (const state of ["requested", "approved", "used"]) {
  test(`P16 an older ${state} round survives restart with an unbound worker`, () => {
    const f = fixture(required, "org_write", { agent: "ep_worker" })
    const round = f.ask(f.peer)
    if (state !== "requested") f.decide(round, f.peer)
    if (state === "used") f.close()
    const before = f.list()
    f.bindings.set(f.worker.principal, null)
    const prior = JSON.stringify([f.admin.principal, f.owner.principal])
    f.db.query("UPDATE obj_items SET review_contributors = ?").run(prior)
    const obj = f.reopen()
    const call = (method: string, p: Params = {}, as = f.admin) => obj.call(as, method, { item: f.id, ...p })
    expect(call("obj_reviews")).toEqual(before)
    expect(f.db.query("SELECT review_contributors FROM obj_items").get()).toEqual({ review_contributors: prior })
    if (state === "requested") call("obj_review_decide", { review: round.id, decision: "approved" }, f.peer)
    if (state !== "used") expect(call("obj_update", { set: { state: "done" } })).toMatchObject({ state: "done" })
    expect(f.db.query("SELECT summary FROM obj_events WHERE summary = 'Independent review dismissed'").all()).toHaveLength(0)
  })
}

test("P16 missing former contributors neither dismiss a round nor block the next request", () => {
  for (const slot of ["creator", "requested_by", "last_agent"]) {
    const f = fixture()
    const former = f.agent("ep_former", f.peer)
    const round = f.ask(f.peer)
    const table = slot === "requested_by" ? "obj_reviews" : "obj_items"
    f.db.query(`UPDATE ${table} SET ${slot} = ?`).run(former.principal)
    for (const controller of [f.peer.principal, null]) {
      f.bindings.set(former.principal, controller)
      f.identityChanged()
      expect(f.list().reviews).toMatchObject([{ id: round.id, state: "requested" }])
    }
    expect(f.ask(f.peer).state).toBe("requested")
  }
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
  expect(f.db.query("SELECT outcome FROM obj_wakes ORDER BY rowid").all()).toEqual([
    { outcome: "fresh" },
    { outcome: "throttled" },
    { outcome: "fresh" },
    { outcome: "fresh" },
  ])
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

test("a mixed batch closes an imported child and its project with separate approvals", () => {
  const f = fixture()
  const template = f.call("obj_put", { type: "template", space: f.space.id, kind: "project", name: "Release", fields: { status: "completed" } })
  refused(() => f.create({ kind: "project", template: template.id }), "scope_refused", "review_required")
  const project = f.create({ kind: "project", template: template.id, status: "in_progress" })
  const batch = (...ops: Params[]) => f.call("obj_batch", { ops }).results
  const params = { parent: project.id, kind: "issue", title: "Work", ext_key: "ledger:1", created_at: "2020-01-01T00:00:00Z" }
  const [child] = batch({ method: "obj_create", params }, { method: "obj_put", params: { type: "link", item: "$0", ...pr } })
  const update = (item: string, set: Params) => ({ method: "obj_update", params: { item, set } })
  refused(() => batch(update(child.id, { state: "done", title: "Updated", body: "Imported" })), "invalid_params", undefined, { op: 0 })
  for (const item of [child, project]) f.decide(f.ask(f.root, f.admin, item.id))
  batch(
    update(child.id, { state: "done" }),
    { method: "obj_put", params: { type: "comment", item: "$0", body: "Shipped" } },
    update(project.id, { status: "completed" }),
  )
  expect(f.get(project.id).rollup).toMatchObject({ issues: 1, completed: 1, points_completed: 1 })
  for (const item of [child, project]) {
    const done = f.get(item.id)
    expect(done).toMatchObject({ state_category: "completed", review: { latest: { used_version: done.version } } })
  }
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

const guardError = "review required: this store needs an engine with review support"

function legacyWrites(f: Fixture, space: string = f.space.id, item = f.id) {
  return {
    close: () => f.sql.all("UPDATE obj_items SET state = 'done', state_cat = 'completed', version = version + 1 WHERE id = ?", item),
    insert: () =>
      f.sql.all(
        `INSERT INTO obj_items (id, space, number, kind, title, body, state, state_cat, priority, prio_rank, creator, path, depth, rank, created_at, updated_at, version)
         SELECT 'old-' || id, id, next_number, 'issue', 'Imported', '', 'done', 'completed', 0, 5, created_by, '/old/', 0, 'a', 1, 1, 1
         FROM obj_spaces WHERE id = ?`,
        space,
      ),
    settings: () => f.sql.all("UPDATE obj_spaces SET settings = '{}' WHERE id = ?", space),
  }
}

for (const op of ["close", "insert", "settings"] as const) {
  test(`local review guards roll back a legacy ${op} write`, () => {
    const f = fixture()
    const child = f.create({ parent: f.id })
    const write = legacyWrites(f, f.space.id, child.id)[op]
    const snapshot = () => ({
      items: f.sql.all("SELECT * FROM obj_items ORDER BY id"),
      spaces: f.sql.all("SELECT * FROM obj_spaces"),
      events: f.sql.all("SELECT * FROM obj_events ORDER BY seq"),
    })
    const before = snapshot()
    const attempt = f.db.transaction(() => {
      f.sql.all("UPDATE obj_spaces SET seq = seq + 1, next_number = next_number + 1")
      f.sql.all("UPDATE obj_items SET r_completed = r_completed + 1, p_completed = p_completed + 1 WHERE id = ?", f.id)
      f.sql.all(`INSERT INTO obj_events (space, seq, id, at, actor, type, summary) SELECT id, seq, 'old', 1, created_by, 'updated', 'old' FROM obj_spaces`)
      write()
    })
    expect(attempt).toThrow(guardError)
    expect(snapshot()).toEqual(before)
  })
}

test("local review guards accept an unused or matching approval only for its item", () => {
  const f = fixture()
  const { close } = legacyWrites(f)
  const pending = f.ask()
  expect(close).toThrow(guardError)
  f.decide(pending)
  expect(legacyWrites(f, f.space.id, f.create().id).close).toThrow(guardError)
  close()
  expect(f.get()).toMatchObject({ state_category: "completed", review: { latest: { used_version: null } } })

  const other = fixture()
  other.decide(other.ask())
  other.close()
  const version = other.set({ state: "todo" }).version
  const retry = legacyWrites(other).close
  expect(retry).toThrow(guardError)
  other.sql.all("UPDATE obj_reviews SET used_version = ?", version + 1)
  retry()
  expect(other.get()).toMatchObject({ state_category: "completed", version: version + 1 })
})

for (const condition of ["canceled", "archived"] as const) {
  test(`local review guards roll back legacy completion of an approved ${condition} item only in required mode`, () => {
    const f = fixture()
    f.decide(f.ask())
    const { close } = legacyWrites(f)
    const prepare = () => {
      if (condition === "canceled") f.sql.all("UPDATE obj_items SET state = 'canceled', state_cat = 'canceled', version = version + 1 WHERE id = ?", f.id)
      else f.sql.all("UPDATE obj_items SET archived_at = 1, version = version + 1 WHERE id = ?", f.id)
    }
    const attempt = f.db.transaction(() => {
      prepare()
      close()
    })
    const before = f.get()
    expect(before.review.latest).toMatchObject({ state: "approved", used_version: null })
    expect(attempt).toThrow(guardError)
    expect(f.get()).toEqual(before)

    prepare()
    f.blocked()
    f.change(none)
    close()
    expect(f.get().state_category).toBe("completed")
  })
}

test("local review guards follow each space's stored mode through disablement and re-enablement", () => {
  const f = fixture()
  const space = f.call("obj_space_create", { slug: "plain", key: "PL" }).id
  const item = f.create({ space }).id
  const plain = legacyWrites(f, space, item)
  const guarded = legacyWrites(f)
  for (const write of Object.values(plain)) write()
  expect(f.sql.all("SELECT id FROM obj_items WHERE space = ? AND state_cat = 'completed'", space)).toHaveLength(2)
  for (const write of Object.values(guarded)) expect(write).toThrow(guardError)
  const review = { ...required, default_reviewer: "me" }
  const other = f.call("obj_space_create", { slug: "other", key: "OT", settings: { review } }).id
  const stillRequired = legacyWrites(f, other, f.create({ space: other }).id)
  f.change(none)
  for (const write of Object.values(guarded)) write()
  expect(f.get().state_category).toBe("completed")
  for (const write of Object.values(stillRequired)) expect(write).toThrow(guardError)
  f.change(required)
  guarded.close()
  f.set({ state: "todo" })
  for (const write of Object.values(guarded)) expect(write).toThrow(guardError)
})

test("local review guards ignore malformed stored settings and reject losing a required review object", () => {
  const f = fixture()
  const space = f.call("obj_space_create", { slug: "broken", key: "BR" }).id
  const item = f.create({ space }).id
  const settings = (id: string, value: string) => f.sql.all("UPDATE obj_spaces SET settings = ? WHERE id = ?", value, id)
  settings(space, "{broken")
  refused(() => f.get(item), "unavailable")
  expect(legacyWrites(f).close).toThrow(guardError)
  for (const write of Object.values(legacyWrites(f, space, item))) write()
  for (const value of ["{broken", '{"review":null}', '{"review":[]}', '{"review":"required"}']) expect(() => settings(f.space.id, value)).toThrow(guardError)
  expect(f.get().review.mode).toBe("required")
})

function guards(db: Database) {
  return db.query<{ name: string }, []>("SELECT name FROM sqlite_schema WHERE type = 'trigger' AND name GLOB 'obj_review_guard_v1_*' ORDER BY name").all()
}

test("local review guards commit with the first policy and writer fence", () => {
  const f = fixture(null)
  expect(guards(f.db)).toHaveLength(0)
  f.db.run("CREATE TRIGGER fail_event BEFORE INSERT ON obj_events BEGIN SELECT RAISE(ABORT, 'no event'); END")
  expect(() => f.change(required)).toThrow("no event")
  expect(guards(f.db)).toHaveLength(0)
  expect(f.sql.all("SELECT 1 FROM obj_review_policy WHERE space = ''")).toHaveLength(0)
  expect(f.get().review.mode).toBe("none")
  f.db.run("DROP TRIGGER fail_event")
  f.change(required)
  expect(guards(f.db)).toHaveLength(3)
  expect(legacyWrites(f).close).toThrow(guardError)
})

test("local broker and engine migrations restore missing review guards once on a fenced store", () => {
  const { db, core } = localRounds()
  const initial = guards(db)
  expect(initial).toHaveLength(3)
  for (const migrate of [() => localBroker(db), () => core.objectives.migrate()]) {
    for (const { name } of initial) db.run(`DROP TRIGGER ${name}`)
    expect(guards(db)).toHaveLength(0)
    expect(db.query("SELECT 1 FROM obj_review_policy WHERE space = ''").get()).toBeTruthy()
    migrate()
    expect(guards(db)).toEqual(initial)
    const version = db.query("PRAGMA schema_version").get()
    migrate()
    expect(db.query("PRAGMA schema_version").get()).toEqual(version)
    expect(() => db.run("UPDATE obj_spaces SET settings = '{}'")).toThrow(guardError)
  }
})

test("provider migrations leave a fenced store without SQLite review guards", () => {
  const f = fixture(null)
  delete f.host.localSqlite
  f.change(required)
  f.reopen().migrate()
  expect(guards(f.db)).toHaveLength(0)
})

test("hub migrations install and repair SQLite review guards even without review support", () => {
  const f = fixture(null)
  delete f.host.localSqlite
  f.change(required)
  class Hub extends RelayCore {
    protected override objHome() {
      return "org"
    }
  }
  const hub = new Hub(f.sql, { hash: (v) => v, transaction: (fn) => f.db.transaction(fn)() })
  hub.migrate()
  expect(hub.objParts()).toEqual(OBJ_PARTS)
  expect(guards(f.db)).toHaveLength(3)
  for (const { name } of guards(f.db)) f.db.run(`DROP TRIGGER ${name}`)
  hub.objectives.migrate()
  expect(guards(f.db)).toHaveLength(3)
  expect(legacyWrites(f).close).toThrow(guardError)
})

test("a partial review host cannot advertise the part with a controller stub", () => {
  const f = fixture(null)
  for (const hook of ["verifiedRoot", "identityRevision", "descendants", "reviewPass", "humanCount"] as const) {
    const host = { ...f.host }
    delete host[hook]
    expect(f.reopen(host).reviewsEnabled).toBe(false)
  }
})

test("the writer fence survives disablement, migration and restart without scanning spaces", () => {
  for (const initial of [true, false]) {
    const f = fixture(initial ? required : null)
    const reopen = () => f.reopen({ ...f.host, reviews: false })
    const writer = reopen()
    const write = (obj = writer) => obj.call(f.admin, "obj_update", { item: f.id, set: { state: "todo" } })
    if (!initial) {
      expect(write()).toMatchObject({ state: "todo" })
      f.change(required)
    }
    f.change(none)
    refused(() => write(), "unavailable")
    const queries = spyOn(f.db, "query")
    refused(() => write(), "unavailable")
    expect(queries.mock.calls).toHaveLength(0)
    queries.mockRestore()
    refused(() => write(reopen()), "unavailable")
    f.db.run("DELETE FROM obj_review_policy WHERE space = ''")
    f.obj.migrate()
    refused(() => write(reopen()), "unavailable")
    expect(f.close()).toMatchObject({ state: "done" })
  }
})

test("the writer fence blocks RPC releases but allows host releases with or without controller bindings", () => {
  for (const bound of [true, false]) {
    const f = fixture(required, "org_write", { agent: "ep_worker" })
    f.parents.set(f.worker.principal, f.root.principal)
    const host = { ...f.host, reviews: false }
    if (!bound) delete host.controller
    const writer = f.reopen(host)
    const agent = f.worker.principal
    refused(() => writer.call(f.admin, "obj_release", { agent }), "unavailable")
    expect(f.db.transaction(() => writer.release(agent, "parent", true))()).toBe(1)
    expect(f.get()).toMatchObject({ agent: f.root.principal, last_agent: agent })
    const ids = bound ? [f.admin.principal, f.owner.principal, f.peer.principal] : [f.admin.principal, f.owner.principal]
    expect(f.db.query("SELECT review_contributors FROM obj_items").get()).toEqual({ review_contributors: JSON.stringify(ids) })
    expect(writer.release(f.root.principal)).toBe(1)
  }
})

test("the writer fence allows host grant mapping and records controller transfers", () => {
  const f = fixture()
  const writer = f.reopen({ ...f.host, reviews: false })
  expect(writer.mapObjective(f.admin, f.worker.principal, { item: f.id }, "Task", null)).toMatchObject({ item: f.id })
  f.bindings.set(f.worker.principal, f.peer.principal)
  f.db.transaction(() => writer.controllerChanged(f.worker.principal))()
  expect(f.db.query("SELECT review_contributors FROM obj_items").get()).toEqual({
    review_contributors: JSON.stringify([f.admin.principal, f.owner.principal, f.peer.principal]),
  })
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

type Fixture = ReturnType<typeof fixture>

function handback(f: Fixture, body = "Here is the work", state = "in_review") {
  return [
    { method: "obj_put", params: { type: "comment", kind: "handback", item: f.id, body } },
    { method: "obj_put", params: { type: "link", item: "$0.item", ...pr } },
    { method: "obj_update", params: { item: "$1.item", set: { state } } },
    { method: "obj_release", params: { agent: f.worker.principal, to: "parent" } },
  ]
}

test("E4 hand-back pins the released issue, replaces a round and replays once", () => {
  const f = fixture()
  f.change({ ...required, default_reviewer: f.root.principal })
  const parent = f.agent("ep_parent", f.owner)
  f.parents.set(f.worker.principal, parent.principal)
  f.set({ agent: f.worker.principal })
  const other = f.create({ agent: f.worker.principal, state: "in_review" })
  f.link()
  const original = f.decide(f.ask())
  const stale = f.params()
  const batch = () => f.call("obj_batch", { ops: handback(f), client_id: "fleet" }, f.worker)
  const result = batch()
  const after = f.get()
  expect(after).toMatchObject({ state: "in_review", agent: parent.principal, version: stale.if_version + 2 })
  expect(f.list().reviews).toMatchObject([
    { state: "requested", reviewer: f.root.principal, requested_by: f.worker.principal, version: after.version, material: after.review.material },
    { id: original.id, state: "dismissed", dismissal: "replaced" },
  ])
  expect(f.get(other.id).review.latest).toBeNull()
  expect(result.results[0].body).toBe("Here is the work")
  const count = f.emittedSeqs.length
  expect(batch()).toEqual(result)
  expect(f.emittedSeqs).toHaveLength(count)
  refused(() => f.call("obj_review_request", stale), "conflict", undefined, { version: after.version })
})

test("E4 invalid defaults keep the hand-back and trim the same stored and replayed comment", () => {
  for (const cause of ["self", "departed", "class", "unbound", "parent"]) {
    const f = fixture()
    f.set({ agent: f.worker.principal })
    f.change({ mode: "required", reviewer: "orchestrator", default_reviewer: cause === "self" ? f.worker.principal : f.root.principal })
    if (cause === "departed") f.principals.delete(f.root.principal)
    if (cause === "class") f.principals.get(f.root.principal)!.kind = "human"
    if (cause === "unbound") f.bindings.set(f.root.principal, null)
    if (cause === "parent") f.parents.set(f.worker.principal, f.root.principal)
    const ops = handback(f, "🧪".repeat(16384))
    const comment = { ...ops[0]!.params, client_id: "comment" }
    const batch = () => f.call("obj_batch", { ops: [{ method: "obj_put", params: comment }, ...ops.slice(1)], client_id: "batch" })
    const result = batch()
    const body = result.results[0].body as string
    expect(body).toBe(`${"🧪".repeat(16377)}\n\nA reviewer must be named.`)
    expect(new TextEncoder().encode(body).length).toBeLessThanOrEqual(65536)
    expect(f.call("obj_records", { type: "comment", item: f.id }).records[0].body).toBe(body)
    expect(f.call("obj_put", comment)).toEqual(result.results[0])
    expect(batch()).toEqual(result)
    expect(f.list().reviews).toEqual([])
    expect(f.get().state).toBe("in_review")
  }
})

test("E4 only a fresh contiguous hand-back with a real transition requests review", () => {
  const f = fixture()
  const batch = (ops: unknown[]) => {
    f.set({ agent: f.worker.principal })
    return f.call("obj_batch", { ops })
  }
  expect(batch(handback(f)).results[0].body).toBe("Here is the work")
  f.change({ ...required, default_reviewer: f.peer.principal })
  batch(handback(f))
  batch(handback(f, "looks fine", "blocked"))
  const [comment, link, move, release] = handback(f)
  batch([comment])
  batch([{ method: "obj_update", params: { item: f.id, set: { state: "in_review" } } }, release])
  f.set({ state: "todo" })
  batch([
    comment,
    { method: "obj_put", params: { type: "link", item: f.create().id, ...pr } },
    { method: "obj_update", params: { item: f.id, set: { state: "in_review" } } },
    release,
  ])
  f.set({ state: "todo" })
  batch([comment, link, move, { method: "obj_release", params: { agent: f.worker.principal, to: "none" } }])
  f.set({ state: "canceled" })
  batch(handback(f))
  expect(f.list().reviews).toEqual([])
  f.set({ state: "todo" })
  batch([comment, { method: "obj_update", params: { item: "$0.item", set: { state: "in_review" } } }, release])
  expect(f.list().reviews).toHaveLength(1)
})

test("E4 an unrelated release cannot request review or replace an approval", () => {
  for (const moved of [0, 1]) {
    const f = fixture()
    f.change({ ...required, default_reviewer: f.peer.principal })
    f.set({ agent: f.agent("ep_other", f.owner).principal })
    if (moved) f.create({ agent: f.worker.principal })
    f.link()
    const approval = f.decide(f.ask())
    const batch = f.call("obj_batch", { ops: handback(f) })
    expect(batch.results.at(-1)).toEqual({ moved })
    expect(f.list().reviews).toEqual([approval])
    expect(f.close().state).toBe("done")
  }
})

test("E4 system hand-back keeps the release and asks for a named reviewer", () => {
  const f = fixture()
  f.change({ ...required, default_reviewer: f.peer.principal })
  f.set({ agent: f.worker.principal })
  const batch = () => f.call("obj_batch", { ops: handback(f), client_id: "system-handback" }, { ...f.admin, principal: "system" })
  const result = batch()
  expect(result.results[0].body).toBe("Here is the work\n\nA reviewer must be named.")
  expect(result.results.at(-1)).toEqual({ moved: 1 })
  expect(f.call("obj_records", { type: "comment", item: f.id }).records[0].body).toBe(result.results[0].body)
  expect(f.get()).toMatchObject({ agent: null, state: "in_review", review: { latest: null } })
  expect(batch()).toEqual(result)
})

test("E4 failed request storage rolls back hand-back, release, link and comment", () => {
  const f = fixture()
  f.change({ ...required, default_reviewer: f.peer.principal })
  f.set({ agent: f.worker.principal })
  const before = f.get()
  const count = f.emittedSeqs.length
  f.db.run("CREATE TRIGGER fail_request BEFORE INSERT ON obj_reviews BEGIN SELECT RAISE(ABORT, 'no storage'); END")
  expect(() => f.call("obj_batch", { ops: handback(f) })).toThrow("no storage")
  expect(f.get()).toEqual(before)
  expect(f.emittedSeqs).toHaveLength(count)
  expect(f.list().reviews).toEqual([])
})

function history(f: Fixture, item = f.id) {
  return f.call("obj_events", { space: f.space.id, item }).events as import("./obj-types").ObjEvent[]
}

test("E5 defaults and guest triage reject completed configuration, imports and expanded children", () => {
  const f = fixture(none, "org_read")
  const space = f.space.id
  const settings = (settings: Params) => f.call("obj_space_update", { space, set: { settings } })
  for (const field of ["default_state", "triage_state"]) {
    settings({ [field]: "done" })
    refused(() => f.change(required), "invalid_params")
    settings({ [field]: field === "default_state" ? "backlog" : "triage" })
  }
  f.change(required)
  f.member(f.peer)
  for (const field of ["default_state", "triage_state"]) {
    const unsafe = { [field]: "done" }
    refused(() => settings(unsafe), "invalid_params")
    refused(() => f.call("obj_space_create", { slug: "bad", key: "BD", settings: { review: required, ...unsafe } }), "invalid_params")
    const state = f.call("obj_put", { space, type: "state", name: field, category: "unstarted" })
    settings({ [field]: state.id })
    refused(() => f.call("obj_put", { space, type: "state", id: state.id, category: "completed" }), "invalid_params")
    expect(f.create({}, field === "default_state" ? f.admin : f.owner).state).toBe(state.id)
  }
  const template = f.call("obj_put", {
    space,
    type: "template",
    kind: "project",
    name: "Ship",
    children: [
      { kind: "issue", title: "A" },
      { kind: "issue", title: "B", state: "done" },
    ],
  })
  const count = f.emittedSeqs.length
  refused(() => f.create({ kind: "project", template: template.id }), "scope_refused", "review_required")
  refused(() => f.create({ state: "done", ext_key: "old-1", created_at: "2020-01-01T00:00:00Z" }), "scope_refused", "review_required")
  expect(f.emittedSeqs).toHaveLength(count)
  const imported = f.create({ ext_key: "old-1" })
  expect(imported.number).toBe(4)
  f.decide(f.ask(f.peer, f.admin, imported.id), f.peer)
  expect(f.set({ state: "done" }, imported.id).state).toBe("done")
})

test("E5 state migration consumes all approvals together or rolls every row back", () => {
  const f = fixture()
  const space = f.space.id
  const state = f.call("obj_put", { type: "state", space, name: "Final check", category: "started" })
  f.set({ state: state.id })
  const other = f.create({ state: state.id })
  f.decide(f.ask())
  const migrate = () => f.call("obj_rm", { type: "state", space, id: state.id, move_to: "done" })
  const initial = history(f)
  refused(() => f.call("obj_put", { type: "state", space, id: state.id, category: "completed" }), "invalid_params")
  refused(migrate, "scope_refused", "review_required")
  expect(history(f)).toEqual(initial)
  expect(f.get()).toMatchObject({ state: state.id, review: { latest: { used_version: null } } })
  expect(f.get(other.id).state).toBe(state.id)
  f.decide(f.ask(f.root, f.admin, other.id))
  migrate()
  for (const item of [f.id, other.id]) {
    const done = f.get(item)
    expect(done.state).toBe("done")
    expect(history(f, item).at(-1)?.changes?.review?.to).toMatchObject({ state: "approved", used_version: done.version })
  }
})

test("E5 archive and restore preserve history, suspend space review and require a fresh approval", () => {
  const f = fixture(none)
  const old = f.create({ archived: true })
  f.change(required)
  refused(() => f.create({ archived: true }), "scope_refused", "close_first")
  refused(() => f.set({ archived: true }), "scope_refused", "close_first")
  refused(() => f.ask(f.root, f.admin, old.id), "invalid_params")
  refused(() => f.set({ state: "done" }, old.id), "scope_refused", "review_required")
  f.set({ archived: false }, old.id)
  const pending = f.ask(f.root, f.admin, old.id)
  const approved = f.decide(f.ask())
  const archive = (archived: boolean) => f.call("obj_space_update", { space: f.space.id, set: { archived } })
  archive(true)
  for (const round of [pending, approved]) {
    expect(f.list({ item: round.item }).reviews[0]).toMatchObject({ state: "dismissed", dismissal: "space_archived", decision: round.decision })
  }
  refused(() => f.ask(), "invalid_params")
  f.blocked()
  archive(false)
  f.blocked()
  f.decide(f.ask())
  const used = f.close().version
  f.set({ archived: true })
  refused(() => f.set({ state: "todo" }), "scope_refused", "close_first")
  f.set({ archived: false })
  expect(f.get().review.latest.used_version).toBe(used)
  f.set({ state: "todo" })
  f.blocked()
  f.ask()
  f.call("obj_put", { type: "relation", relation: "duplicate", item: f.id, to: old.id })
  expect(f.list().reviews[0].dismissal).toBe("canceled")
  expect(f.set({ archived: true }).state).toBe("canceled")
})

test("E5 completed material includes link heads and direct child adds, moves, restores and reopens", () => {
  const f = fixture(none)
  const child = f.create({ parent: f.id, state: "canceled", archived: true })
  const other = f.create()
  const link = f.link()
  const removed = f.link({ url: `${url}/archived` })
  f.call("obj_rm", { type: "link", id: removed.id })
  f.close()
  f.change(required)
  const before = f.get()
  for (const edit of [
    () => f.set({ title: "changed" }),
    () => f.set({ body: "changed", state: "todo" }),
    () => f.link({ meta: { sha: "2" } }),
    () => f.link({ url: `${url}/more` }),
    () => f.call("obj_rm", { type: "link", id: link.id }),
    () => f.call("obj_put", { type: "link", id: link.id, archived: true }),
    () => f.call("obj_put", { type: "link", id: removed.id, archived: false }),
    () => f.create({ parent: f.id }),
    () => f.set({ parent: f.id }, other.id),
    () => f.set({ archived: false }, child.id),
  ])
    refused(edit, "scope_refused", "reopen_first")
  expect(f.get()).toEqual(before)
  f.link({ meta: { ...pr.meta, checks: "pass" } })
  const done = f.call("obj_put", { type: "state", space: f.space.id, name: "Released", category: "completed" })
  f.set({ priority: 2, state: done.id })
  expect(f.get().review.material).toBe(before.review.material)
  f.set({ state: "todo" })
  f.set({ archived: false }, child.id)
  f.decide(f.ask())
  f.close()
  refused(() => f.set({ state: "todo" }, child.id), "scope_refused", "reopen_first")
  expect(f.get(child.id).state).toBe("canceled")
})

test("E5 both grant paths isolate refused children, claim and release recheck the reviewer", () => {
  const f = fixture()
  const spec = { item: f.id, kind: "issue" } as const
  const grant = () => f.obj.mapObjective(f.admin, f.worker.principal, spec, "Task", null)
  f.decide(f.ask())
  expect(grant()).toMatchObject({ short_id: "WK-2" })
  expect(f.list().reviews[0].dismissal).toBe("material_changed")
  f.decide(f.ask())
  f.close()
  const before = f.get()
  const mark = f.emittedSeqs.length
  f.db.transaction(() => {
    expect(grant()).toBeNull()
    expect(f.db.inTransaction).toBe(true)
  })()
  expect(f.call("obj_grant_map", { granter: f.admin.principal, endpoint: f.worker.principal, objective: spec }, { ...f.admin, principal: "system" })).toBeNull()
  expect(f.emittedSeqs).toHaveLength(mark)
  expect(f.get()).toEqual(before)
  expect(f.create().number).toBe(3)
  f.set({ state: "todo" })
  f.ask()
  f.call("obj_claim", { item: f.id }, f.root)
  expect(f.list().reviews[0].dismissal).toBe("ineligible")
  f.call("obj_claim", { item: f.id, release: true }, f.root)
  f.deny(f.root)
  f.decide(f.ask(f.owner), f.owner)
  f.call("obj_claim", { item: f.id }, f.root)
  f.call("obj_release", { agent: f.root.principal, to: f.worker.principal })
  expect(f.list().reviews[0].dismissal).toBe("ineligible")
  f.blocked()
})

test("E5 mirror sync can accompany state and status changes except transitions to completed", () => {
  const f = fixture()
  f.call("obj_space_update", {
    space: f.space.id,
    set: { settings: { mirrors: { tracker: { enabled: true, direction: "both", owns: { state: "external" } } } } },
  })
  const external = { tracker: { id: "7", synced_version: "v1" } }
  f.blocked()
  expect(f.set({ state: "in_review", external })).toMatchObject({ state: "in_review", external })
  const project = f.create({ kind: "project" })
  expect(f.set({ status: "in_progress", ext_key: "sync" }, project.id)).toMatchObject({ status: "in_progress", ext_key: "sync" })
  refused(() => f.set({ status: "completed", ext_key: "sync" }, project.id), "invalid_params")
  f.decide(f.ask())
  refused(() => f.set({ state: "done", external }), "invalid_params")
  const done = f.close()
  f.set({ external: { tracker: { id: "7", synced_version: String(done.version) } } })
  expect(f.get().review.latest.used_version).toBe(done.version)
  expect(f.set({ state: "todo", external })).toMatchObject({ state: "todo", external })
})

function endpoint(presence: import("./objectives").ObjEndpointState["presence"]) {
  return {
    presence,
    status: null,
    status_at: null,
    revivable: false,
    wake: null,
    waking: false,
    declined: null,
    retired: false,
    stale: false,
    title: null,
    machine: null,
    harness: null,
    session: null,
    transcript: null,
    cwd: null,
  }
}

function sendBack(f: Fixture, review: ObjReview, as = f.root) {
  return f.call(
    "obj_review_decide",
    { item: review.item, review: review.id, decision: "changes_requested", comment: "Please revise this", client_id: `send-${review.id}` },
    as,
  )
}

test("E6 one send-back dispatch on changed or unchanged work for a human or agent verdict, including retries", () => {
  for (const [presence, outcome] of [
    ["online", "live"],
    ["hibernated", "waking"],
    ["offline", "queued"],
  ] as const) {
    for (const same of [true, false]) {
      const f = fixture()
      const reviewer = same ? f.root : f.peer
      const target = f.worker.principal
      f.endpoints.set(target, endpoint(presence))
      f.set({ state: same ? "in_progress" : "in_review", agent: target })
      const review = f.ask(reviewer, f.worker)
      f.delivered.length = 0
      const result = sendBack(f, review, reviewer)
      expect(result.wake).toEqual({ target, outcome })
      expect(sendBack(f, review, reviewer)).toEqual(result)
      const events = history(f).filter((e) => e.seq > review.request_seq)
      expect(events.map((e) => e.type)).toEqual(same ? ["updated", "woke"] : ["updated", "state", "woke"])
      expect(events.at(-1)).toMatchObject({ actor: reviewer.principal, changes: { wake: { to: { target, outcome, reason: "sent_back" } } } })
      expect(f.delivered).toHaveLength(presence === "online" ? 1 : 0)
      expect(f.requests).toHaveLength(presence === "online" ? 0 : 1)
      if (presence === "online")
        expect(f.delivered[0]).toMatchObject({ actor: reviewer.principal, to: [target], obj: { seq: events.at(-1)!.seq, type: "woke" } })
      else
        expect(f.requests[0]).toMatchObject({
          actor: reviewer.principal,
          to: target,
          kind: "request",
          strict: false,
          obj: { seq: events.at(-1)!.seq, type: "woke" },
        })
      expect(f.db.query("SELECT by,reason,outcome FROM obj_wakes").all()).toEqual([{ by: reviewer.principal, reason: "sent_back", outcome }])
    }
  }
})

test.each(["revoked", "reassigned"])("E6 %s send-back targets skip the wake and every replay reports skipped", (change) => {
  const reassign = change === "reassigned"
  for (const presence of ["online", "hibernated"] as const) {
    const f = fixture(required, "private")
    f.member(f.worker)
    if (reassign) f.member(f.root)
    f.member(f.peer, "admin")
    const target = f.worker.principal
    f.endpoints.set(target, endpoint(presence))
    f.set({ agent: target, state: "in_review" })
    const request = f.ask(f.peer, f.worker)
    f.delivered.length = 0
    const params = { item: f.id, review: request.id, decision: "changes_requested", comment: "Please revise", client_id: "verdict" }
    const ops = [
      { method: "obj_review_decide", params },
      reassign
        ? { method: "obj_update", params: { item: f.id, set: { agent: f.root.principal } } }
        : { method: "obj_space_member", params: { space: f.space.id, principal: target, remove: true } },
    ]
    const batch = () => f.call("obj_batch", { ops, client_id: "send-back" }, f.peer)
    const result = batch()
    expect(reassign ? f.delivered.filter((d) => d.obj.type === "woke") : f.delivered).toEqual([])
    expect(f.requests).toEqual([])
    const wake = { target, outcome: "skipped" }
    expect(result.results[0].wake).toEqual(wake)
    expect(history(f).find((e) => e.type === "woke")?.changes?.wake?.to).toMatchObject(wake)
    expect(f.db.query("SELECT outcome FROM obj_wakes").all()).toEqual([{ outcome: "skipped" }])
    expect(batch()).toEqual(result)
    expect(f.call("obj_review_decide", params, f.peer)).toEqual(result.results[0])
  }
})

test("E6 last_agent gets one wake after hand-back, throttling suppresses a second", () => {
  const f = fixture()
  const target = f.worker.principal
  f.endpoints.set(target, endpoint("hibernated"))
  f.parents.set(target, f.agent("ep_parent", f.owner).principal)
  f.set({ agent: target })
  f.change({ ...required, default_reviewer: f.root.principal })
  f.call("obj_batch", { ops: handback(f) })
  f.delivered.length = 0
  expect(sendBack(f, f.list().reviews[0]).wake).toEqual({ target, outcome: "waking" })
  expect(sendBack(f, f.ask()).wake).toEqual({ target, outcome: "throttled" })
  expect(f.requests.map((r) => r.to)).toEqual([target])
  expect(f.delivered.filter((d) => d.to.includes(target))).toEqual([])
  expect(history(f).filter((e) => e.type === "woke")).toHaveLength(2)
})

test("E6 fresh lane only for absent, missing, retired or roleless targets", () => {
  for (const cause of ["absent", "missing", "retired", "roleless"]) {
    const f = fixture(required, "private")
    f.member(f.peer)
    f.member(f.worker)
    const target = cause === "absent" ? null : f.worker.principal
    f.set({ agent: target, state: "in_review" })
    if (target && cause !== "missing") f.endpoints.set(target, { ...endpoint("online"), retired: cause === "retired" })
    if (cause === "roleless") f.call("obj_space_member", { space: f.space.id, principal: target, remove: true })
    const review = f.ask(f.peer)
    f.delivered.length = 0
    expect(sendBack(f, review, f.peer).wake).toEqual({ target, outcome: "fresh" })
    expect(f.requests).toEqual([])
    expect(f.delivered).toEqual([])
    expect(f.db.query("SELECT principal FROM obj_notifs WHERE event = ''").all()).toEqual([{ principal: f.admin.principal }])
  }
})

test("E6 refused delivery keeps the verdict and storage failure rolls back every effect", () => {
  for (const presence of ["online", "hibernated"] as const) {
    const f = fixture()
    const target = f.worker.principal
    f.endpoints.set(target, endpoint(presence))
    f.set({ agent: target, state: "in_review" })
    const review = f.ask()
    const before = f.get()
    const mark = f.emittedSeqs.length
    const initial = history(f)
    f.delivered.length = 0
    const fail = (): never => {
      throw new RelayError("unavailable", "store failed")
    }
    f.host.request = fail
    f.host.deliver = fail
    refused(() => sendBack(f, review), "unavailable")
    expect(f.get()).toEqual(before)
    expect(history(f)).toEqual(initial)
    expect(f.emittedSeqs).toHaveLength(mark)
    expect(f.db.query("SELECT * FROM obj_wakes").all()).toEqual([])
    expect(f.delivered).toEqual([])
    f.host.request = () => {
      throw new RelayError("policy_refused", "unreachable")
    }
    f.host.deliver = () => false
    const result = sendBack(f, review)
    expect(result.wake).toEqual({ target, outcome: "skipped" })
    expect(sendBack(f, review)).toEqual(result)
    expect(f.get()).toMatchObject({ state: "in_progress", review: { latest: { state: "changes_requested" } } })
    expect(history(f).filter((e) => e.type === "woke")).toHaveLength(1)
  }
})

test("round events have consecutive seq, minimal changes, fixed summaries and temporary audience", () => {
  const f = fixture()
  f.set({ agent: f.worker.principal })
  f.delivered.length = 0
  const note = "Do not quote this"
  const first = f.call("obj_review_request", { ...f.params(), request_note: note }, f.worker).review as ObjReview
  f.decide(first, f.root, { comment: note })
  expect(f.delivered.map((d) => d.to)).toEqual([[f.root.principal], [f.worker.principal]])
  expect(JSON.stringify(f.delivered)).not.toContain(note)
  f.set({ body: "Revision" })
  f.set({ priority: 1 })
  const second = f.decide(f.ask())
  const done = f.close()
  const events = history(f)
  expect(events.map((e) => e.seq)).toEqual(events.map((_, i) => i + events[0]!.seq))
  const reviews = events.filter((e) => e.changes?.review)
  const side = (id: string, state: string, used_version: number | null = null, dismissal: string | null = null) => ({ id, state, used_version, dismissal })
  expect(reviews.map((e) => e.changes?.review)).toEqual([
    { from: null, to: side(first.id, "requested") },
    { from: side(first.id, "requested"), to: side(first.id, "approved") },
    { from: side(first.id, "approved"), to: side(first.id, "dismissed", null, "material_changed") },
    { from: null, to: side(second.id, "requested") },
    { from: side(second.id, "requested"), to: side(second.id, "approved") },
    { from: side(second.id, "approved"), to: side(second.id, "approved", done.version) },
  ])
  expect(reviews[0]!.seq).toBe(first.request_seq)
  expect(reviews[3]!.seq).toBe(second.request_seq)
  for (const e of reviews) expect(e).toMatchObject({ record: null, type: "updated", summary: expect.stringMatching(/^Independent review/) })
  expect(JSON.stringify(reviews)).not.toContain(note)
  const inbox = f.call("obj_inbox", {}, f.root).notifications
  expect(inbox.map((n: { reason: string }) => n.reason)).toEqual(["subscribed", "assigned", "subscribed", "assigned"])
  expect(JSON.stringify(inbox)).not.toContain(note)
  expect(f.list({}, f.root).reviews[1].comment).toBe(note)
})

test("revoked reviewers and requesters receive no new notification rows", () => {
  const f = fixture(required, "private")
  for (const who of [f.peer, f.root, f.worker]) f.member(who)
  f.set({ agent: f.worker.principal })
  const request = f.ask(f.root, f.worker)
  for (const principal of [f.worker.principal, f.root.principal]) f.call("obj_space_member", { space: f.space.id, principal, remove: true })
  expect(f.list().reviews[0]).toMatchObject({ dismissal: "ineligible" })
  expect(
    f.db
      .query("SELECT principal FROM obj_notifs WHERE item = ? AND seq > ? AND principal IN (?, ?)")
      .all(f.id, request.request_seq, f.worker.principal, f.root.principal),
  ).toEqual([])
})

test("review messages and reads recheck visibility, including queued messages and replay", () => {
  const f = fixture(required, "private")
  f.member(f.root)
  f.member(f.peer)
  const space = f.space.id
  const hidden = f.create({ space: f.call("obj_space_create", { slug: "hidden", key: "HD" }).id })
  f.call("obj_put", { type: "relation", relation: "related", item: f.id, to: hidden.id })
  const request = { ...f.params(), request_note: hidden.id, client_id: "original" }
  const first = f.call("obj_review_request", request)
  const get = () => f.call("obj_get", { item: f.id, include: ["events", "relations"], reviews: true }, f.root)
  const context = () => f.call("obj_context", { item: f.id, reviews: true }, f.root)
  for (const view of [get(), context(), f.call("obj_inbox", {}, f.root), f.delivered]) {
    expect(JSON.stringify(view)).not.toContain(hidden.id)
    expect(JSON.stringify(view)).not.toContain(hidden.short_id)
  }
  expect(JSON.stringify(get().events)).toContain('"hidden":true')
  expect(context().related).toHaveLength(0)
  const verdict = { item: f.id, review: first.review.id, decision: "approved", client_id: "vote" }
  f.call("obj_review_decide", verdict, f.root)
  f.delivered.length = 0
  f.call("obj_batch", {
    ops: [
      { method: "obj_review_request", params: f.params() },
      { method: "obj_space_member", params: { space, principal: f.root.principal, remove: true } },
    ],
  })
  expect(f.delivered).toEqual([])
  expect(f.list().reviews[0].dismissal).toBe("ineligible")
  for (const read of [get, context, () => f.list({}, f.root), () => f.call("obj_review_decide", verdict, f.root)]) refused(read, "not_found")
  expect(f.call("obj_inbox", {}, f.root).notifications).toEqual([])
})

test("peer decisions precede owner review and bind cursors and context to the exact caller", () => {
  const f = fixture()
  for (let i = 0; i < 2; i++) f.create({ state: "in_review", owner: f.peer.principal, priority: 1 })
  const round = f.ask(f.peer)
  f.call("obj_inbox_mark", { all: true, archived: true }, f.peer)
  const page = (reviews: boolean, cursor?: string, as = f.peer) => f.call("obj_items", { view: "decisions", reviews, limit: 1, count: true, cursor }, as)
  const first = page(true)
  expect(first.total).toBe(3)
  expect(first.items[0]).toMatchObject({ id: f.id, decision_reason: "peer_review" })
  expect(page(true, first.cursor).items[0].decision_reason).toBe("review")
  const legacy = page(false)
  expect(legacy.total).toBe(2)
  refused(() => page(false, first.cursor), "invalid_params")
  refused(() => page(true, legacy.cursor), "invalid_params")
  expect(page(true, undefined, f.root).total).toBe(0)
  for (const method of ["obj_get", "obj_context"]) {
    const reason = (reviews: boolean) => f.call(method, { item: f.id, view: "decision", reviews }, f.peer).reason
    expect(reason(true)).toBe("peer_review")
    expect(reason(false)).toBeNull()
  }
  f.decide(round, f.peer)
  expect(page(true).total).toBe(2)
})

test("E7 competing requests, verdict, edit and close serialize across migration and restart", () => {
  const f = fixture()
  const pins = f.params()
  const round = f.ask()
  refused(() => f.call("obj_review_request", pins), "scope_refused", "review_stale")
  f.blocked()
  f.decide(round)
  refused(() => sendBack(f, round), "scope_refused", "review_stale")
  f.set({ body: "After approval" })
  f.blocked()
  const next = f.decide(f.ask())
  const version = f.close().version
  refused(() => f.set({ body: "After close" }), "scope_refused", "reopen_first")
  const restarted = f.reopen()
  restarted.migrate()
  restarted.migrate()
  expect(restarted.call(f.admin, "obj_reviews", { item: f.id })).toMatchObject({
    reviews: [
      { ...next, used_version: version },
      { id: round.id, dismissal: "material_changed" },
    ],
  })
  const events = history(f).filter((e) => e.changes?.review)
  expect(events).toHaveLength(6)
  expect(events.at(-1)?.changes?.review?.to).toMatchObject({ id: next.id, used_version: version })
  expect(restarted.call(f.admin, "obj_update", { item: f.id, set: { state: "done" } })).toMatchObject({ version })
  expect(history(f).filter((e) => e.changes?.review)).toEqual(events)
})

test("E7 child reopen and parent close each block the other in either batch order", () => {
  const f = fixture()
  const child = f.create({ parent: f.id, state: "canceled" })
  f.decide(f.ask())
  const close = { method: "obj_update", params: { item: f.id, set: { state: "done" } } }
  const reopen = { method: "obj_update", params: { item: child.id, set: { state: "todo" } } }
  const before = history(f)
  for (const first of [true, false]) {
    refused(() => f.call("obj_batch", { ops: first ? [close, reopen] : [reopen, close] }), "scope_refused", first ? "reopen_first" : "review_required", {
      op: 1,
    })
    expect(history(f)).toEqual(before)
    expect(f.get(child.id).state).toBe("canceled")
    expect(f.get().review.latest.used_version).toBeNull()
  }
  f.set({ state: "todo" }, child.id)
  f.blocked()
})

test("E7 role loss, host reconciliation and identity changes at commit cannot race an approval", () => {
  const f = fixture(required, "org_read")
  f.member(f.peer)
  f.member(f.root)
  const pending = f.ask()
  f.member(f.peer, "guest")
  refused(() => f.decide(pending), "scope_refused", "review_stale")
  f.member(f.peer)
  const next = f.ask()
  const controller = f.host.controller!
  const before = history(f)
  f.host.controller = (id) => {
    f.identityChanged()
    return controller(id)
  }
  refused(() => f.decide(next), "unavailable")
  f.host.controller = controller
  expect(history(f)).toEqual(before)
  f.decide(next)
  f.unknown.add(f.root.principal)
  f.identityChanged()
  f.blocked()
  const dismissed = history(f).filter((e) => e.changes?.review && e.actor === "system")
  expect(dismissed).toHaveLength(1)
  expect(dismissed[0]!.changes?.review?.to).toMatchObject({ id: next.id, state: "dismissed", dismissal: "ineligible" })
})

test("E5 host failure after a verdict or a consumed approval leaks no event or notification", () => {
  const f = fixture()
  f.set({ agent: f.worker.principal })
  const request = f.ask(f.root, f.worker)
  const deliver = f.host.deliver
  for (const action of [() => f.decide(request), f.close]) {
    const before = f.get()
    const seqs = [...f.emittedSeqs]
    const notes = f.db.query("SELECT * FROM obj_notifs").all()
    f.host.deliver = () => {
      throw new Error("storage")
    }
    refused(action, "unavailable")
    expect(f.emittedSeqs).toEqual(seqs)
    expect(f.db.query("SELECT * FROM obj_notifs").all()).toEqual(notes)
    expect(f.db.query("SELECT * FROM obj_wakes").all()).toEqual([])
    expect(f.get()).toEqual(before)
    f.host.deliver = deliver
    action()
  }
  expect(f.get().review.latest.used_version).toBe(f.get().version)
})

test("E6 local host rolls back an enlisted live wake when the final write fails", () => {
  const peer: ObjCaller = { principal: "mb_peer", kind: "member", steward: false }
  class Local extends RelayCore {
    protected override objHost() {
      const host = super.objHost()
      const principal = host.principal
      const controller = host.controller!
      host.principal = (id) => (id === peer.principal ? { id, kind: "member", name: "peer", address: "local/peer" } : principal(id))
      host.controller = (id) => (id === peer.principal ? id : controller(id))
      return host
    }
  }
  const db = new Database(":memory:")
  const core = new Local(
    { all: <T>(q: string, ...p: (string | number | null)[]) => db.query(q).all(...p) as T[] },
    { hash: (v) => v, transaction: (fn) => db.transaction(fn)(), hostWriteFails: '"outcome":"live"' },
  )
  core.migrate()
  const worker = core.claim({ handle: "worker", harness: "codex" }).endpoint.id
  const call = (method: string, p: Params) => core.objCall({ kind: "human", tty: true }, method, p) as Params
  const space = call("obj_space_create", { slug: "work", key: "WK", access: "org_write", settings: { review: required } }).id
  const item = call("obj_create", { space, kind: "issue", agent: worker, state: "in_review", title: "Work" }).id
  const { material } = call("obj_reviews", { item })
  const request = call("obj_review_request", { item, reviewer: peer.principal, if_review: null, if_material: material, if_version: 1 }).review as ObjReview
  core.takeObjOutbox()
  const messages = () => db.query("SELECT COUNT(*) AS n FROM messages").get()
  const before = messages()
  refused(() => core.objCallAs(peer, "obj_review_decide", { item, review: request.id, decision: "changes_requested", comment: "Revise" }), "unavailable")
  expect(core.takeObjOutbox()).toEqual({ deliveries: [], events: [], chats: [] })
  expect(messages()).toEqual(before)
  expect(db.query("SELECT * FROM obj_wakes").all()).toEqual([])
  expect(call("obj_get", { item, reviews: true })).toMatchObject({ state: "in_review", review: { latest: { state: "requested" } } })
})

test("E6 the requesting parent gets one status while the released worker gets the wake", () => {
  const f = fixture()
  const lead = f.agent("ep_parent", f.owner)
  f.parents.set(f.worker.principal, lead.principal)
  f.endpoints.set(f.worker.principal, endpoint("hibernated"))
  f.set({ agent: f.worker.principal, state: "in_review" })
  f.call("obj_release", { agent: f.worker.principal })
  const request = f.ask(f.root, lead)
  f.delivered.length = 0
  expect(sendBack(f, request).wake).toEqual({ target: f.worker.principal, outcome: "waking" })
  expect(f.delivered).toMatchObject([{ to: [lead.principal], obj: { type: "updated" } }])
  expect(f.requests.map((r) => r.to)).toEqual([f.worker.principal])
})
