import { mkdtempSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { Database } from "bun:sqlite"
import { expect, spyOn, test } from "bun:test"
import { ObjectivesClient } from "./obj-client"
import type { ObjCaller, ObjItemView } from "./obj-types"
import { cut, encodeCursor, parseObjQuery, rankAfter, rankBetween, todayIn } from "./obj-query"
import { migrateObjectives, type ObjEndpointState, type ObjHost, Objectives } from "./objectives"
import { doSql } from "./do-sql"
import type { Sql, SqlValue } from "./sql"
import { type World, world } from "./objectives.test-helpers"

const err = (fn: () => unknown): string => {
  try {
    fn()
  } catch (e) {
    return (e as { code: string }).code
  }
  return "ok"
}

function seeded() {
  const w = world()
  const space = w.call(w.human, "obj_space_create", { slug: "scp", key: "SCP", name: "SCP" })
  return { w, space }
}

test("an unbound outgoing holder adds no marker on release with review disabled", () => {
  const { w } = seeded()
  const worker = w.agent("ep_worker")
  w.call(w.human, "obj_space_member", { space: "scp", principal: worker.principal, role: "member" })
  w.host.controller = () => w.human.principal
  const created = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "Work", agent: worker.principal })
  w.host.controller = (id) => (id === worker.principal ? null : id)
  expect(w.call(w.human, "obj_release", { agent: worker.principal, to: "none" })).toMatchObject({ moved: 1 })
  const done = w.call(w.human, "obj_update", { item: created.id, set: { state: "done" } })
  expect(done.state).toBe("done")
  expect(done).not.toHaveProperty("review_contributors")
  expect(w.db.query("SELECT review_contributors FROM obj_items").get()).toEqual({ review_contributors: JSON.stringify([w.human.principal]) })
})

test("spaces get keys and items get short ids and addresses", () => {
  const { w, space } = seeded()
  expect(space).toMatchObject({ address: "local/scp", key: "SCP", role: "admin", access: "private" })
  const p = w.call(w.human, "obj_create", { space: "local/scp", kind: "project", title: "Objectives core" })
  const i = w.call(w.human, "obj_create", { parent: p.short_id, kind: "issue", title: "Write the contract" })
  expect(p).toMatchObject({ short_id: "SCP-1", address: "local/scp/SCP-1", slug: "objectives-core", owner: "ep_human" })
  expect(i).toMatchObject({ short_id: "SCP-2", project: p.id, parent: p.id, state: "backlog", state_category: "backlog" })
  expect(w.call(w.human, "obj_get", { item: "local/scp/objectives-core" }).id).toBe(p.id)
  expect(w.call(w.human, "obj_get", { item: "SCP-2" }).id).toBe(i.id)
  expect(err(() => w.call(w.human, "obj_space_create", { slug: "scp", key: "OTHER" }))).toBe("invalid_params")
  expect(err(() => w.call(w.human, "obj_space_create", { slug: "inbox", key: "INB" }))).toBe("invalid_params")
})

test("a private space is not_found to an agent that is not a member, and tree membership reaches its workers", () => {
  const { w } = seeded()
  const lead = w.agent("ep_lead")
  const worker = w.agent("ep_worker")
  w.parents.set("ep_worker", "ep_lead")
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "secret" })
  expect(err(() => w.call(lead, "obj_get", { item: "SCP-1" }))).toBe("not_found")
  expect(err(() => w.call(lead, "obj_get", { item: "SCP-99" }))).toBe("not_found")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_lead", role: "member", tree: true })
  expect(w.call(worker, "obj_get", { item: "SCP-1" }).title).toBe("secret")
  expect(w.call(worker, "obj_spaces", {}).spaces.map((s: { slug: string }) => s.slug)).toEqual(["scp"])
})

test("an agent edits only items its tree works on or that it created, and never sets an owner", () => {
  const { w } = seeded()
  const lead = w.agent("ep_lead")
  const worker = w.agent("ep_worker")
  const other = w.agent("ep_other")
  w.parents.set("ep_worker", "ep_lead")
  for (const a of ["ep_lead", "ep_other"]) w.call(w.human, "obj_space_member", { space: "scp", principal: a, role: "member", tree: true })
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "lane", agent: "ep_lead" })
  const i = w.call(w.human, "obj_create", { parent: p.id, kind: "issue", title: "task" })
  expect(w.call(worker, "obj_update", { item: i.id, set: { state: "in_progress" } }).state).toBe("in_progress")
  expect(err(() => w.call(other, "obj_update", { item: i.id, set: { state: "done" } }))).toBe("scope_refused")
  expect(err(() => w.call(worker, "obj_update", { item: i.id, set: { owner: "ep_bob" } }))).toBe("scope_refused")
  const mine = w.call(other, "obj_create", { space: "scp", kind: "issue", title: "own" })
  expect(mine.owner).toBeNull()
  expect(w.call(other, "obj_update", { item: mine.id, set: { priority: "high" } }).priority).toBe(2)
  expect(err(() => w.call(other, "obj_create", { space: "scp", kind: "project", title: "nope" }))).toBe("scope_refused")
  expect(w.call(other, "obj_claim", { item: mine.id }).agent).toBe("ep_other")
  expect(err(() => w.call(lead, "obj_claim", { item: mine.id }))).toBe("scope_refused")
})

test("an agent creates a project only under one, even when agents_edit is all", () => {
  const { w } = seeded()
  const other = w.agent("ep_other")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_other", role: "member" })
  w.call(w.human, "obj_space_update", { space: "scp", set: { settings: { agents_edit: "all" } } })
  expect(err(() => w.call(other, "obj_create", { space: "scp", kind: "project", title: "Top level" }))).toBe("scope_refused")
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "lane" })
  expect(w.call(other, "obj_create", { parent: p.id, kind: "project", title: "sub" }).parent).toBe(p.id)
  w.call(other, "obj_create", { space: "scp", kind: "initiative", title: "goal" })
})

test("rollups follow state, estimate, moves and archives along the ancestor chain", () => {
  const { w } = seeded()
  const top = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "top" })
  const sub = w.call(w.human, "obj_create", { parent: top.id, kind: "project", title: "sub" })
  const a = w.call(w.human, "obj_create", { parent: sub.id, kind: "issue", title: "a", estimate: 3 })
  const b = w.call(w.human, "obj_create", { parent: sub.id, kind: "issue", title: "b" })
  w.call(w.human, "obj_create", { parent: b.id, kind: "issue", title: "b.1", state: "canceled" })
  w.call(w.human, "obj_update", { item: a.id, set: { state: "done" } })
  const r = () => w.call(w.human, "obj_get", { item: top.id }).rollup
  expect(r()).toMatchObject({ issues: 3, completed: 1, canceled: 1, points: 5, points_completed: 3, progress: 0.75 })
  w.call(w.human, "obj_update", { item: b.id, set: { parent: null } })
  expect(r()).toMatchObject({ issues: 1, points: 3, progress: 1 })
  expect(w.call(w.human, "obj_get", { item: b.id }).rollup).toMatchObject({ issues: 1, canceled: 1 })
  w.call(w.human, "obj_update", { item: b.id, set: { parent: top.id } })
  expect(r()).toMatchObject({ issues: 3, points: 5 })
  w.call(w.human, "obj_update", { item: a.id, set: { archived: true } })
  expect(r()).toMatchObject({ issues: 2, completed: 0 })
  expect(err(() => w.call(w.human, "obj_update", { item: top.id, set: { parent: sub.id } }))).toBe("invalid_params")
})

test("filters in both grammars, search ranking and stable cursors", () => {
  const { w } = seeded()
  w.call(w.human, "obj_put", { type: "label", space: "scp", name: "bug", color: "#ff0000" })
  const made: ObjItemView[] = []
  for (let n = 0; n < 30; n++) {
    w.clock.now += 1000
    made.push(
      w.call(w.human, "obj_create", {
        space: "scp",
        kind: "issue",
        title: n === 7 ? "rate limit on publish" : `task ${n}`,
        body: n === 9 ? "the rate limit again" : "",
        priority: n % 5,
        labels: n % 3 === 0 ? ["bug"] : [],
        ext_key: `ledger:${n}`,
      }),
    )
  }
  const page = (params: Record<string, unknown>) => w.call(w.human, "obj_items", { space: "scp", ...params })
  expect(page({ filter: "label:bug" }).items.length).toBe(10)
  expect(page({ filter: { field: "priority", op: "lte", value: "high" }, count: true }).total).toBe(12)
  expect(page({ filter: "priority:<=high -label:bug" }).items.every((i: ObjItemView) => i.priority >= 1 && i.priority <= 2)).toBe(true)
  expect(page({ filter: "ext:ledger:4" }).items.map((i: ObjItemView) => i.short_id)).toEqual(["SCP-5"])
  const hits = page({ q: "rate lim" }).items.map((i: ObjItemView) => i.short_id)
  expect(hits).toEqual(["SCP-8", "SCP-10"])
  expect(page({ q: "SCP-3" }).items[0].short_id).toBe("SCP-3")
  const seen: string[] = []
  let cursor: string | null = null
  do {
    const r = page({ limit: 7, sort: [{ field: "priority", dir: "asc" }], ...(cursor ? { cursor } : {}) })
    seen.push(...r.items.map((i: ObjItemView) => i.id))
    cursor = r.cursor
  } while (cursor)
  expect(new Set(seen).size).toBe(30)
  expect(err(() => w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "dup", ext_key: "ledger:4" }))).toBe("invalid_params")
  expect(parseObjQuery('state:todo,in_progress -label:x "free text" word')).toEqual({
    filter: {
      and: [{ field: "state", op: "in", value: ["todo", "in_progress"] }, { not: { field: "labels", op: "has", value: "x" } }],
    },
    q: "free text word",
  })
})

test("events notify the owner, the agent and subscribers, and loud events reach agents as messages", () => {
  const { w } = seeded()
  const lead = w.agent("ep_lead")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_lead", role: "member" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "work", agent: "ep_lead" })
  expect(w.delivered.at(-1)).toMatchObject({ to: ["ep_lead"], via: "local/#obj.scp.1" })
  w.delivered.length = 0
  w.call(lead, "obj_update", { item: i.id, set: { priority: 1 } })
  expect(w.delivered).toEqual([])
  w.call(lead, "obj_update", { item: i.id, set: { state: "in_review" } })
  const inbox = w.call(w.human, "obj_inbox", {})
  expect(inbox.notifications[0]).toMatchObject({ reason: "review", actor: "ep_lead" })
  w.call(w.human, "obj_put", { type: "comment", item: i.id, body: "looks good @bob" })
  expect(w.call({ principal: "ep_bob", kind: "human", steward: false }, "obj_inbox", {}).notifications[0].reason).toBe("mention")
  expect(w.delivered.at(-1)).toMatchObject({ to: ["ep_lead"] })
  const ev = w.call(w.human, "obj_events", { space: "scp" })
  expect(ev.events.map((e: { type: string }) => e.type)).toEqual(["space", "space", "space", "created", "assigned", "updated", "state", "commented"])
  expect(w.call(w.human, "obj_items", { view: "decisions" }).items).toEqual([expect.objectContaining({ id: i.id, decision_reason: "review" })])
})

test("relations: blocked_by swaps ends, duplicate cancels, and blocked shows", () => {
  const { w } = seeded()
  const a = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "a" })
  const b = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "b" })
  const c = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "c" })
  const rel = w.call(w.human, "obj_put", { type: "relation", item: a.id, relation: "blocked_by", to: b.id })
  expect(rel).toMatchObject({ relation: "blocks", from: b.id, to: a.id })
  expect(w.call(w.human, "obj_get", { item: a.id }).blocked).toBe(true)
  expect(w.call(w.human, "obj_records", { type: "relation", item: a.id }).records[0].relation).toBe("blocked_by")
  w.call(w.human, "obj_put", { type: "relation", item: c.id, relation: "duplicate", to: a.id })
  expect(w.call(w.human, "obj_get", { item: c.id }).state).toBe("canceled")
  w.call(w.human, "obj_update", { item: b.id, set: { state: "done" } })
  expect(w.call(w.human, "obj_get", { item: a.id }).blocked).toBe(false)
})

test("cycles are created ahead, roll unfinished issues over and keep history", () => {
  const { w } = seeded()
  w.call(w.human, "obj_space_update", { space: "scp", set: { cycles: { weeks: 1, starts_on: "2026-12-07" } } })
  const cycles = w.call(w.human, "obj_records", { type: "cycle", space: "scp" }).records
  expect(cycles.map((c: { status: string }) => c.status)).toEqual(["current", "upcoming", "upcoming"])
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", cycle: cycles[0].id, estimate: 2 })
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "y", cycle: cycles[0].id, state: "done" })
  expect(w.call(w.human, "obj_items", { space: "scp", filter: "cycle:current" }).items.length).toBe(2)
  w.clock.now += 7 * 86_400_000
  expect(w.call(w.human, "obj_get", { item: i.id }).cycle).toBe(cycles[1].id)
  const past = w.call(w.human, "obj_records", { type: "cycle", space: "scp" }).records[0]
  expect(past).toMatchObject({ status: "past" })
  expect(past.rollup.history.length).toBeGreaterThan(0)
})

test("changing cycle settings keeps the day's first history point", () => {
  const { w } = seeded()
  w.call(w.human, "obj_space_update", { space: "scp", set: { cycles: { weeks: 1, starts_on: "2026-12-09" } } })
  const [current] = w.call(w.human, "obj_records", { type: "cycle", space: "scp" }).records
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", cycle: current.id, estimate: 1 })
  w.clock.now += 3_600_000
  w.call(w.human, "obj_space_update", { space: "scp", set: { cycles: { weeks: 1, starts_on: "2026-12-09", rollover: false } } })
  const [after] = w.call(w.human, "obj_records", { type: "cycle", space: "scp" }).records
  expect(after.id).toBe(current.id)
  expect(after.rollup.history).toEqual([{ date: "2026-12-09", points: 0, points_completed: 0, points_started: 0 }])
})

test("idempotent calls, version conflicts, batches and credential refusal", () => {
  const { w } = seeded()
  const a = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "a", client_id: "c1" })
  expect(w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "a", client_id: "c1" }).id).toBe(a.id)
  expect(err(() => w.call(w.human, "obj_update", { item: a.id, if_version: 7, set: { title: "b" } }))).toBe("conflict")
  const r = w.call(w.human, "obj_batch", {
    ops: [
      { method: "obj_create", params: { space: "scp", kind: "project", title: "p" } },
      { method: "obj_create", params: { parent: "$0", kind: "issue", title: "child" } },
    ],
  })
  expect(r.results[1].parent).toBe(r.results[0].id)
  const before = w.call(w.human, "obj_items", { space: "scp", count: true }).total
  expect(
    err(() =>
      w.call(w.human, "obj_batch", {
        ops: [
          { method: "obj_create", params: { space: "scp", kind: "issue", title: "rolled back" } },
          { method: "obj_create", params: { space: "scp", kind: "nope", title: "x" } },
        ],
      }),
    ),
  ).toBe("invalid_params")
  expect(w.call(w.human, "obj_items", { space: "scp", count: true }).total).toBe(before)
  expect(err(() => w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "key scp_t_secret" }))).toBe("secret_refused")
})

test("release hands open items to the spawn parent and keeps the owner", () => {
  const { w } = seeded()
  w.agent("ep_lead")
  w.agent("ep_worker")
  w.parents.set("ep_worker", "ep_lead")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_lead", role: "member", tree: true })
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "w", agent: "ep_worker" })
  expect(w.obj.release("ep_worker")).toBe(1)
  expect(w.call(w.human, "obj_get", { item: i.id })).toMatchObject({ agent: "ep_lead", owner: "ep_human" })
})

test("appended ranks stay short and sorted, and a rank fits between any two", () => {
  let last: string | null = null
  const appended: string[] = []
  for (let n = 0; n < 20000; n++) {
    last = rankAfter(last)
    appended.push(last)
  }
  expect([...appended].sort()).toEqual(appended)
  expect(appended.at(-1)!.length).toBe(5)

  let lo: string | null = null
  const ranks: string[] = []
  for (let n = 0; n < 50; n++) {
    lo = rankBetween(lo, null)
    ranks.push(lo)
  }
  expect([...ranks].sort()).toEqual(ranks)
  const mid = rankBetween("a", "b")
  expect(mid > "a" && mid < "b").toBe(true)
})

test("a removed member hears nothing more of the space, and loses its subscriptions", () => {
  const { w } = seeded()
  w.agent("ep_a")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_a", role: "member" })
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", agent: "ep_a" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_a", remove: true })
  w.delivered.length = 0
  w.call(w.human, "obj_put", { type: "comment", item: i.id, body: "secret plans" })
  expect(w.delivered).toEqual([])
  expect(w.call(w.agent("ep_a"), "obj_inbox", {}).notifications).toEqual([])
})

test("an agent admin still never configures the space or sets an owner", () => {
  const { w } = seeded()
  const a = w.agent("ep_a")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_a", role: "admin" })
  expect(err(() => w.call(a, "obj_space_update", { space: "scp", set: { access: "org_write" } }))).toBe("scope_refused")
  expect(err(() => w.call(a, "obj_space_member", { space: "scp", principal: "ep_bob", role: "admin" }))).toBe("scope_refused")
  const i = w.call(a, "obj_create", { space: "scp", kind: "issue", title: "x" })
  expect(err(() => w.call(a, "obj_update", { item: i.id, set: { owner: "ep_human" } }))).toBe("scope_refused")
  expect(err(() => w.call(a, "obj_put", { type: "label", space: "scp", name: "l" }))).toBe("scope_refused")
})

test("a guest files to triage and sets no state, owner or agent", () => {
  const { w } = seeded()
  w.agent("ep_g")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "guest" })
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  expect(w.call(bob, "obj_create", { space: "scp", kind: "issue", title: "report" }).state).toBe("triage")
  expect(err(() => w.call(bob, "obj_create", { space: "scp", kind: "issue", title: "x", state: "done" }))).toBe("scope_refused")
  expect(err(() => w.call(bob, "obj_create", { space: "scp", kind: "issue", title: "x", owner: "ep_human" }))).toBe("scope_refused")
})

test("a move that also changes state and estimate keeps both rollups right", () => {
  const { w } = seeded()
  const p1 = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p1" })
  const p2 = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p2" })
  const i = w.call(w.human, "obj_create", { parent: p1.id, kind: "issue", title: "i" })
  w.call(w.human, "obj_update", { item: i.id, set: { parent: p2.id, estimate: 5, state: "done" } })
  expect(w.call(w.human, "obj_get", { item: p1.id }).rollup).toMatchObject({ issues: 0, points: 0 })
  expect(w.call(w.human, "obj_get", { item: p2.id }).rollup).toMatchObject({ issues: 1, points: 5, points_completed: 5 })
})

test("a moved project beside a namesake gets a free slug", () => {
  const { w } = seeded()
  const a = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "a" })
  w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "core" })
  const inner = w.call(w.human, "obj_create", { parent: a.id, kind: "project", title: "core" })
  expect(w.call(w.human, "obj_update", { item: inner.id, set: { parent: null } }).slug).toBe("core-2")
  expect(w.call(w.human, "obj_get", { item: "local/scp/core-2" }).id).toBe(inner.id)
})

test("an explicit project slug is stored as given, and a title is normalized only for a default slug", () => {
  const { w } = seeded()
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "Build Tools", slug: "build--tools" })
  expect(p.slug).toBe("build--tools")
  expect(w.call(w.human, "obj_get", { item: "local/scp/build--tools" }).id).toBe(p.id)
  expect(w.call(w.human, "obj_update", { item: p.id, set: { slug: "tools-" } }).slug).toBe("tools-")
  expect(w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "Build  Tools!" }).slug).toBe("build-tools")
})

test("release hands only to an agent, and authority by an admin grant counts like ancestry", () => {
  const { w } = seeded()
  const boss = w.agent("ep_boss")
  w.agent("ep_w")
  for (const a of ["ep_boss", "ep_w"]) w.call(w.human, "obj_space_member", { space: "scp", principal: a, role: "member" })
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", agent: "ep_w" })
  expect(err(() => w.call(w.human, "obj_release", { agent: "ep_w", to: "ep_human" }))).toBe("invalid_params")
  expect(err(() => w.call(boss, "obj_update", { item: i.id, set: { priority: 1 } }))).toBe("scope_refused")
  w.admins.add("ep_boss>ep_w")
  expect(w.call(boss, "obj_update", { item: i.id, set: { priority: 1 } }).priority).toBe(1)
})

test("the steward may be named owner in a private space it never joined", () => {
  const { w } = seeded()
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", owner: null })
  expect(w.call(w.human, "obj_update", { item: i.id, set: { owner: "me" } }).owner).toBe("ep_human")
})

test("a past cycle keeps its numbers, history repeats quiet days and scope_added counts additions", () => {
  const { w } = seeded()
  w.call(w.human, "obj_space_update", { space: "scp", set: { cycles: { weeks: 1, starts_on: "2026-12-07" } } })
  const [cur] = w.call(w.human, "obj_records", { type: "cycle", space: "scp" }).records
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "done", cycle: cur.id, state: "done" })
  const open = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "open", cycle: cur.id, estimate: 4 })
  w.call(w.human, "obj_update", { item: open.id, set: { estimate: 1 } })
  w.clock.now += 2 * 86_400_000
  w.call(w.human, "obj_get", { item: open.id })
  w.clock.now += 5 * 86_400_000
  w.call(w.human, "obj_get", { item: open.id })
  const past = w.call(w.human, "obj_records", { type: "cycle", space: "scp" }).records[0]
  expect(past.rollup).toMatchObject({ issues: 2, completed: 1, scope_added: 5 })
  const dates = past.rollup.history.map((h: { date: string }) => h.date)
  expect(dates).toEqual(["2026-12-07", "2026-12-08", "2026-12-09", "2026-12-10", "2026-12-11", "2026-12-12", "2026-12-13"])
})

test("relations page past hidden ones, records answer hidden like missing, and links and relations archive", () => {
  const { w } = seeded()
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV" })
  const a = w.agent("ep_a")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_a", role: "member" })
  const x = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x" })
  const hiddenItem = w.call(w.human, "obj_create", { space: "priv", kind: "issue", title: "h" })
  const y = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "y" })
  w.call(w.human, "obj_put", { type: "relation", item: x.id, relation: "related", to: hiddenItem.id })
  w.clock.now += 1
  w.call(w.human, "obj_put", { type: "relation", item: x.id, relation: "blocks", to: y.id })
  const page = w.call(a, "obj_records", { type: "relation", item: x.id, limit: 1 })
  expect(page.records.map((r: { to: string }) => r.to)).toEqual([y.id])
  const c = w.call(w.human, "obj_put", { type: "comment", item: hiddenItem.id, body: "c" })
  expect(() => w.call(a, "obj_rm", { type: "comment", id: c.id })).toThrow(`no comment ${c.id}`)
  expect(() => w.call(a, "obj_rm", { type: "comment", id: "cmt_nope" })).toThrow("no comment cmt_nope")
  const link = w.call(w.human, "obj_put", { type: "link", item: x.id, url: "https://example.com/pr/1", kind: "pr" })
  w.call(w.human, "obj_rm", { type: "link", id: link.id })
  expect(w.call(w.human, "obj_get", { item: x.id }).links_count).toBe(0)
  expect(w.call(w.human, "obj_put", { type: "link", item: x.id, url: "https://example.com/pr/1" }).id).toBe(link.id)
})

test("the relation cap holds on both ends", () => {
  const w = world()
  const obj = new Objectives(
    { all: <T>(q: string, ...p: (string | number | null)[]) => (w.obj as unknown as { sql: { all: (q: string, ...p: unknown[]) => T[] } }).sql.all(q, ...p) },
    (fn) => fn(),
    (w.obj as unknown as { host: ObjHost }).host,
    { objRelationsMax: 2 },
  )
  obj.call(w.human, "obj_space_create", { slug: "scp", key: "SCP" })
  const target = obj.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "t" }) as ObjItemView
  for (let n = 0; n < 2; n++) {
    const src = obj.call(w.human, "obj_create", { space: "scp", kind: "issue", title: `s${n}` }) as ObjItemView
    obj.call(w.human, "obj_put", { type: "relation", item: src.id, relation: "blocks", to: target.id })
  }
  const third = obj.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "s2" }) as ObjItemView
  expect(err(() => obj.call(w.human, "obj_put", { type: "relation", item: third.id, relation: "blocks", to: target.id }))).toBe("too_large")
})

test("a listing without a limit pages within an objPageMax below 50", () => {
  const w = world()
  const obj = new Objectives(
    { all: <T>(q: string, ...p: (string | number | null)[]) => (w.obj as unknown as { sql: { all: (q: string, ...p: unknown[]) => T[] } }).sql.all(q, ...p) },
    (fn) => fn(),
    (w.obj as unknown as { host: ObjHost }).host,
    { objPageMax: 2 },
  )
  obj.call(w.human, "obj_space_create", { slug: "scp", key: "SCP" })
  for (let n = 0; n < 3; n++) obj.call(w.human, "obj_create", { space: "scp", kind: "issue", title: `i${n}` })
  const items = obj.call(w.human, "obj_items", { space: "scp" }) as { items: unknown[]; cursor: string | null }
  expect([items.items.length, items.cursor !== null]).toEqual([2, true])
  expect(Array.isArray((obj.call(w.human, "obj_records", { type: "state", space: "scp" }) as { records: unknown[] }).records)).toBe(true)
  expect(Array.isArray((obj.call(w.human, "obj_inbox", {}) as { notifications: unknown[] }).notifications)).toBe(true)
})

test("batched creates keep their client_id idempotency", () => {
  const { w } = seeded()
  const op = { method: "obj_create", params: { space: "scp", kind: "issue", title: "once", client_id: "b1" } }
  const first = w.call(w.human, "obj_batch", { ops: [op] }).results[0]
  expect(w.call(w.human, "obj_batch", { ops: [op] }).results[0].id).toBe(first.id)
})

test("editing a status update changes health with an event and a new version", () => {
  const { w } = seeded()
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p" })
  const u = w.call(w.human, "obj_put", { type: "update", item: p.id, health: "on_track", body: "fine" })
  const v = w.call(w.human, "obj_get", { item: p.id }).version
  w.call(w.human, "obj_put", { type: "update", id: u.id, health: "off_track" })
  const after = w.call(w.human, "obj_get", { item: p.id })
  expect(after).toMatchObject({ health: "off_track" })
  expect(after.version).toBe(v + 1)
  expect(w.call(w.human, "obj_events", { space: "scp" }).events.at(-1)).toMatchObject({ type: "updated", record: { type: "update" } })
})

test("a saved text view keeps its search words, ranking puts all-title matches first, and state sorts by position", () => {
  const { w } = seeded()
  const old = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "rate limit", state: "todo" })
  w.clock.now += 1000
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "rate", body: "limit", state: "todo" })
  w.clock.now += 1000
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "other", body: "rate limit", state: "todo" })
  const view = w.call(w.human, "obj_put", { type: "view", space: "scp", name: "v", filter: 'state:todo "rate limit"' })
  expect(w.call(w.human, "obj_items", { view: view.id }).items.map((i: ObjItemView) => i.title)).toEqual(["rate limit", "other", "rate"])
  expect(w.call(w.human, "obj_items", { space: "scp", q: "rate limit" }).items[0].id).toBe(old.id)
  w.call(w.human, "obj_put", { type: "state", space: "scp", name: "Aardvark", category: "unstarted", position: 99 })
  const st = w.call(w.human, "obj_records", { type: "state", space: "scp" }).records.find((x: { name: string }) => x.name === "Aardvark")
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "late", state: st.id })
  const sorted = w.call(w.human, "obj_items", { space: "scp", filter: "state_category:unstarted", sort: [{ field: "state", dir: "asc" }] }).items
  expect(sorted.at(-1).title).toBe("late")
})

test("an initiative counts every linked project beyond the listed page", () => {
  const { w } = seeded()
  const ini = w.call(w.human, "obj_create", { space: "scp", kind: "initiative", title: "goal" })
  for (let n = 0; n < 3; n++) {
    const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: `p${n}`, initiatives: [ini.id] })
    w.call(w.human, "obj_create", { parent: p.id, kind: "issue", title: "i", state: n ? "todo" : "done" })
  }
  expect(w.call(w.human, "obj_get", { item: ini.id })).toMatchObject({ rollup: { issues: 3, completed: 1 }, hidden_projects: 0 })
  expect(w.call(w.human, "obj_get", { item: ini.id }).projects.length).toBe(3)
})

test("watchers get an item as they may see it, not as its writer sees it", () => {
  const { w } = seeded()
  const view = w.obj.itemFor(
    { principal: "ep_nobody", kind: "agent", steward: false },
    w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x" }).id,
  )
  expect(view).toBeNull()
})

const lastEvent = (w: World) => {
  const seq = w.call(w.human, "obj_spaces", { space: "scp" }).spaces[0].seq
  return w.call(w.human, "obj_events", { space: "scp", after: seq - 1 }).events[0]
}

const ep = (over: Partial<ObjEndpointState> = {}): ObjEndpointState => ({
  presence: "online",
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
  harness: "claude-code",
  session: "sess-1",
  transcript: "/t/sess-1.jsonl",
  cwd: "/work",
  ...over,
})

function lane() {
  const { w } = seeded()
  const lead = w.agent("ep_lead")
  const worker = w.agent("ep_w")
  w.parents.set("ep_w", "ep_lead")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_lead", role: "member", tree: true })
  w.endpoints.set("ep_lead", ep())
  w.endpoints.set("ep_w", ep({ presence: "hibernated", revivable: true }))
  const item = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "decide", agent: "ep_w" })
  return { w, lead, worker, item }
}

test("a released item keeps its lane as last_agent and wakes it, not the parent", () => {
  const { w, item } = lane()
  w.obj.release("ep_w")
  expect(w.call(w.human, "obj_get", { item: item.id })).toMatchObject({ agent: "ep_lead", last_agent: "ep_w" })
  expect(w.obj.wakeTarget({ agent: "ep_lead", last_agent: "ep_w" })).toBe("ep_w")
  w.requests.length = 0
  expect(w.call(w.human, "obj_wake", { item: item.id, note: "look again" })).toMatchObject({ outcome: "waking", target: "ep_w" })
  expect(w.requests[0]).toMatchObject({ to: "ep_w", kind: "request", via: "local/#obj.scp.1", obj: { type: "woke" } })
  expect(err(() => w.call(w.human, "obj_wake", { item: item.id }))).toBe("rate_limited")
})

test("a retired current agent hands the wake target back to the previous agent", () => {
  const { w } = seeded()
  for (const a of ["ep_a", "ep_b"]) {
    w.agent(a)
    w.endpoints.set(a, ep())
    w.call(w.human, "obj_space_member", { space: "scp", principal: a, role: "member" })
  }
  const item = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "t", agent: "ep_a" })
  w.call(w.human, "obj_update", { item: item.id, set: { agent: "ep_b" } })
  w.call(w.human, "obj_update", { item: item.id, set: { state: "done" } })
  expect(w.call(w.human, "obj_context", { item: item.id }).agent.principal.id).toBe("ep_b")
  w.endpoints.set("ep_b", ep({ retired: true }))
  expect(w.call(w.human, "obj_context", { item: item.id }).agent.principal.id).toBe("ep_a")
  w.requests.length = 0
  expect(w.call(w.human, "obj_wake", { item: item.id })).toMatchObject({ outcome: "live", target: "ep_a" })
  expect(w.requests.map((r) => r.to)).toEqual(["ep_a"])
})

test("an unwakeable lane gets a fresh lane from the nearest live ancestor agent", () => {
  const { w } = lane()
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "lane", agent: "ep_lead" })
  const i = w.call(w.human, "obj_create", { parent: p.id, kind: "issue", title: "x", agent: "ep_w" })
  w.endpoints.set("ep_w", ep({ presence: "offline", retired: true }))
  w.requests.length = 0
  expect(w.call(w.human, "obj_wake", { item: i.id })).toMatchObject({ outcome: "fresh", to: "ep_lead" })
  expect(w.requests[0]!.text).toContain("needs a fresh lane")
})

test("implicit wakes: a send back, a comment that mentions the agent, and a PR signal; guests may not wake", () => {
  const { w, item } = lane()
  w.call(w.human, "obj_update", { item: item.id, set: { state: "in_review" } })
  w.requests.length = 0
  w.call(w.human, "obj_update", { item: item.id, set: { state: "todo" } })
  expect(w.requests.map((r) => r.text)).toEqual([expect.stringContaining("sent back")])
  w.clock.now += 61_000
  w.call(w.human, "obj_put", { type: "comment", item: item.id, body: "@w please redo" })
  expect(w.requests.length).toBe(2)
  w.clock.now += 61_000
  w.call(w.human, "obj_put", { type: "link", item: item.id, url: "https://example.com/pr/9", kind: "pr", meta: { checks: "fail" }, signal: "check_failed" })
  expect(w.requests.length).toBe(3)
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "guest" })
  expect(err(() => w.call({ principal: "ep_bob", kind: "human", steward: false }, "obj_wake", { item: item.id }))).toBe("scope_refused")
})

test("a send-back wake replaces every message of its update to the target, the assignment's too", () => {
  const { w, item } = lane()
  w.agent("ep_w2")
  w.parents.set("ep_w2", "ep_lead")
  w.endpoints.set("ep_w2", ep({ presence: "hibernated", revivable: true }))
  w.call(w.human, "obj_update", { item: item.id, set: { state: "in_review" } })
  w.requests.length = 0
  w.delivered.length = 0
  w.call(w.human, "obj_update", { item: item.id, set: { state: "todo", agent: "ep_w2" } })
  expect(w.requests.map((r) => r.to)).toEqual(["ep_w2"])
  expect(w.delivered.filter((d) => d.to.includes("ep_w2"))).toEqual([])
})

test("the decision context gathers the open question, the last hand-back, PRs, activity and related items", () => {
  const { w, worker, item } = lane()
  const blocker = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "blocker" })
  w.call(w.human, "obj_put", { type: "relation", item: blocker.id, relation: "blocks", to: item.id })
  w.call(worker, "obj_put", { type: "comment", item: item.id, kind: "handback", body: "did half" })
  w.call(worker, "obj_put", { type: "comment", item: item.id, kind: "question", body: "A or B?" })
  w.call(worker, "obj_put", { type: "link", item: item.id, url: "https://example.com/pr/1", kind: "pr", meta: { checks: "fail", review: "pending" } })
  const ctx = w.call(w.human, "obj_get", { item: item.id, view: "decision" })
  expect(ctx).toMatchObject({
    question: { text: "A or B?", kind: "question", by: "ep_w" },
    last_update: { kind: "handback", text: "did half" },
    checks_failing: 1,
    review_pending: 1,
    agent: { wakeable: "sleeping", hibernated: true },
  })
  expect(ctx.related.map((r: { relation: string }) => r.relation)).toEqual(["blocked_by"])
  w.call(w.human, "obj_put", { type: "comment", item: item.id, body: "B" })
  expect(w.call(w.human, "obj_context", { item: item.id }).question).toBeNull()
})

test("an ask is a comment the host sends; the agent's reply is stored as its answer, and a refused send stays on the comment", () => {
  const { w, item } = lane()
  const r = w.call(w.human, "obj_ask", { item: item.id, text: "status?" })
  expect(r).toMatchObject({ ask: { kind: "ask", body: "status?" }, pending: true, send: { to: "ep_w", thread: `obj:${item.id}` } })
  w.obj.askSent(r.ask.id, { message: "msg_1" })
  expect(w.obj.answered("msg_1", "ep_lead", "not me")).toBe(false)
  expect(w.obj.answered("msg_1", "ep_w", "halfway")).toBe(true)
  expect(w.obj.askAnswer(w.human, r.ask.id)).toMatchObject({ kind: "answer", body: "halfway", author: "ep_w", reply_to: r.ask.id })
  expect(w.obj.askAnswer({ principal: "ep_x", kind: "human", steward: false }, r.ask.id)).toBeNull()
  expect(w.call(w.human, "obj_events", { space: "scp" }).events.map((e: { type: string }) => e.type)).toContain("answered")
  const refused = w.call(w.human, "obj_ask", { item: item.id, text: "again?" })
  w.obj.askSent(refused.ask.id, { error: "inbox_full" })
  expect(w.call(w.human, "obj_records", { type: "comment", item: item.id }).records.find((c: { id: string }) => c.id === refused.ask.id)).toMatchObject({
    error: "inbox_full",
  })
})

test("chat sources refuse absent history, unknown links and disallowed modes before creating or launching anything", () => {
  const { w, item } = lane()
  const before = w.emitted
  for (const [chatSource, code] of [
    [null, "invalid_params"],
    [{ unknown: true }, "unavailable"],
    [{ harness: "claude-code", modes: ["seeded"], rev: "a".repeat(32) }, "invalid_params"],
  ] as const) {
    w.endpoints.set("ep_w", ep({ chatSource }))
    const params = { item: item.id, mode: "fork" }
    expect(err(() => w.call(w.human, "obj_chat_start", params))).toBe(code)
    expect(err(() => w.call(w.agent("ep_w"), "obj_chat_start", params))).toBe("scope_refused")
  }
  expect(w.call(w.human, "obj_chats", { item: item.id }).chats).toEqual([])
  expect(w.emitted).toBe(before)
  expect(w.chatsStarted).toEqual([])
})

test("chat sources select the reported harness and mode, and a replay keeps the original launch", () => {
  const { w, item } = lane()
  const before = w.emitted
  const report = { harness: "claude-custom", modes: ["fork", "seeded"] as const, rev: "b".repeat(32) }
  w.endpoints.set("ep_w", ep({ harness: "codex", session: null, transcript: null, chatSource: report }))
  const params = { item: item.id, client_id: "once" }
  const first = w.call(w.human, "obj_chat_start", params)
  expect(first).toMatchObject({ state: "starting", mode: "fork", harness: report.harness })
  expect(JSON.stringify(first)).not.toContain(report.rev)
  const second = w.call(w.human, "obj_chat_start", { item: item.id, mode: "seeded" })
  expect(second).toMatchObject({ state: "starting", mode: "seeded", harness: report.harness })
  w.endpoints.set("ep_w", ep({ chatSource: null }))
  expect(w.call(w.human, "obj_chat_start", params)).toMatchObject({ id: first.id, mode: "fork", harness: report.harness })
  expect(w.call(w.human, "obj_chats", { item: item.id }).chats).toHaveLength(2)
  expect(w.emitted).toBe(before + 2)
  expect(w.chatsStarted).toMatchObject([
    { chat: first.id, harness: report.harness, mode: "fork", source_rev: report.rev },
    { chat: second.id, harness: report.harness, mode: "seeded", source_rev: report.rev },
  ])
})

test("chat sources check a resolved batch reference and roll back earlier items and starts", () => {
  const { w, item } = lane()
  const before = w.emitted
  w.endpoints.set("ep_w", ep({ chatSource: { harness: "claude", modes: ["seeded"], rev: "c".repeat(32) } }))
  const ops = [
    { method: "obj_chat_start", params: { item: item.id } },
    { method: "obj_create", params: { space: "scp", kind: "issue", title: "work", agent: "ep_w" } },
    { method: "obj_chat_start", params: { item: "$1", mode: "fork" } },
  ]
  expect(err(() => w.call(w.human, "obj_batch", { ops }))).toBe("invalid_params")
  expect(w.call(w.human, "obj_items", { space: "scp", count: true }).total).toBe(1)
  expect(w.call(w.human, "obj_chats", { item: item.id }).chats).toEqual([])
  expect(w.emitted).toBe(before)
  expect(w.chatsStarted).toEqual([])
})

test("a side chat forks the lane's session for its human owner only, and its messages expire with the space's retention", () => {
  const { w, item } = lane()
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  expect(err(() => w.call(w.agent("ep_lead"), "obj_chat_start", { item: item.id }))).toBe("scope_refused")
  const chat = w.call(bob, "obj_chat_start", { item: item.id })
  const handle: string = chat.endpoint
  expect(handle.startsWith("chat-")).toBe(true)
  expect(chat).toMatchObject({ state: "starting", mode: "fork", harness: "claude-code" })
  expect(w.chatsStarted[0]).toMatchObject({ chat: chat.id, session: "sess-1", mode: "fork" })
  w.endpoints.set("ep_w", ep({ harness: "codex" }))
  expect(err(() => w.call(bob, "obj_chat_start", { item: item.id, mode: "fork" }))).toBe("invalid_params")
  w.endpoints.set(`ep_${handle}`, ep())
  w.agent(`ep_${handle}`)
  const launcher = { principal: `ep_${handle}`, kind: "agent" as const, steward: false }
  expect(err(() => w.call(launcher, "obj_chat_state", { chat: chat.id, state: "ready", token: "forged" }))).toBe("not_found")
  w.call(launcher, "obj_chat_state", { chat: chat.id, state: "ready", token: w.chatsStarted[0]!.token })
  w.obj.chatSent(chat.id, w.call(bob, "obj_chat_send", { chat: chat.id, text: "why B?" }).seq)
  w.call(launcher, "obj_chat_reply", { chat: chat.id, text: "because" })
  expect(w.call(bob, "obj_chat_messages", { chat: chat.id }).messages.map((m: { from: string }) => m.from)).toEqual(["human", "chat"])
  expect(err(() => w.call(w.agent("ep_lead"), "obj_chat_messages", { chat: chat.id }))).toBe("not_found")
  expect(w.call(w.agent("ep_lead"), "obj_chats", { item: item.id }).chats[0]).not.toHaveProperty("endpoint")
  const ended = w.call(bob, "obj_chat_end", { chat: chat.id, post: { kind: "decision", text: "go with B" } })
  expect(ended).toMatchObject({ state: "ended", posted: { kind: "decision" } })
  w.clock.now += 31 * 86_400_000
  w.obj.sweepChats()
  expect(w.call(bob, "obj_chat_messages", { chat: chat.id }).messages).toEqual([])
})

test("a removed link restored past the cap is refused, and an older store gains the new columns", () => {
  const db = new Database(":memory:")
  db.run(`CREATE TABLE obj_links (id TEXT PRIMARY KEY, space TEXT NOT NULL, item TEXT NOT NULL, url TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL,
    meta TEXT NOT NULL, created_by TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL)`)
  db.run(`CREATE TABLE obj_idem (caller TEXT, client_id TEXT, payload_hash TEXT, result TEXT, created_at INTEGER, spaces TEXT, PRIMARY KEY (caller,client_id))`)
  db.run(`INSERT INTO obj_idem VALUES ('ep_c','old','hash','{}',1,'[]')`)
  migrateObjectives({ all: <T>(q: string, ...p: (string | number | null)[]) => db.query(q).all(...p) as T[] })
  expect(db.query(`SELECT op_id,send_state,payload_hash,created_at,spaces FROM obj_idem`).get()).toEqual({
    op_id: null,
    send_state: null,
    payload_hash: "hash",
    created_at: 1,
    spaces: "[]",
  })
  expect((db.query(`PRAGMA table_info(obj_links)`).all() as { name: string }[]).map((c) => c.name)).toContain("removed_at")
})

test("a throttled implicit wake holds back the event's message too, and counts against the caller's hourly wakes", () => {
  const { w, item } = lane()
  w.call(w.human, "obj_put", { type: "comment", item: item.id, body: "@w first" })
  const before = w.requests.length
  w.delivered.length = 0
  w.call(w.human, "obj_put", { type: "comment", item: item.id, body: "@w second" })
  expect(w.requests.length).toBe(before)
  expect(w.delivered.flatMap((d) => d.to)).not.toContain("ep_w")
  expect(lastEvent(w)).toMatchObject({ type: "woke", changes: { wake: { to: { outcome: "throttled" } } } })
  for (let n = 0; n < 61; n++) {
    const it = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: `x${n}`, agent: "ep_w" })
    w.call(w.human, "obj_update", { item: it.id, set: { state: "in_review" } })
    w.call(w.human, "obj_update", { item: it.id, set: { state: "todo" } })
  }
  expect(lastEvent(w)).toMatchObject({ type: "woke", changes: { wake: { to: { outcome: "throttled" } } } })
})

test("a PR signal reaches an online agent, and a gone lane gets a fresh lane", () => {
  const { w, item } = lane()
  w.endpoints.set("ep_w", ep({ presence: "online" }))
  const n = w.requests.length
  w.call(w.human, "obj_put", { type: "link", item: item.id, url: "https://example.com/pr/2", kind: "pr", signal: "review" })
  expect(w.requests.length).toBe(n + 1)
  expect(w.obj.wakeTarget({ agent: "ep_lead", last_agent: "ep_deleted" })).toBe("ep_lead")
  w.agent("ep_deleted")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_deleted", role: "member" })
  const gone = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "gone lane", agent: "ep_deleted" }) as { id: string }
  w.obj.release("ep_deleted", "ep_lead")
  w.principals.set("ep_deleted", { id: "ep_deleted", kind: "agent", address: null, name: "deleted" })
  expect(w.call(w.human, "obj_get", { item: gone.id })).toMatchObject({ agent: "ep_lead", last_agent: "ep_deleted" })
  expect(w.obj.wakeTarget({ id: gone.id, agent: "ep_lead", last_agent: "ep_deleted" })).toBe("ep_deleted")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call(w.human, "obj_update", { item: gone.id, set: { owner: "ep_bob" } })
  expect(w.obj.wakeTarget({ id: gone.id, agent: "ep_lead", last_agent: "ep_deleted" })).toBe("ep_deleted")
})

test("the decision context finds an old open question past many comments, reflects cycle upkeep, and a chat seed stops at its event", () => {
  const { w, worker, item } = lane()
  w.clock.now += 1000
  w.call(worker, "obj_put", { type: "comment", item: item.id, kind: "question", body: "old question" })
  for (let n = 0; n < 205; n++) w.call(worker, "obj_put", { type: "comment", item: item.id, body: `note ${n}` })
  expect(w.call(w.human, "obj_context", { item: item.id }).question).toMatchObject({ text: "old question" })
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  expect(err(() => w.call(bob, "obj_chat_start", { item: item.id, at: 99999 }))).toBe("invalid_params")
  const first = w.call(w.human, "obj_events", { space: "scp", item: item.id }).events[0].seq
  w.call(w.human, "obj_update", { item: item.id, set: { title: "renamed", priority: "urgent" } })
  w.call(bob, "obj_chat_start", { item: item.id, at: first })
  const seed = JSON.parse(w.chatsStarted.at(-1)!.seed)
  expect(seed.context.activity.every((e: { seq: number }) => e.seq <= first)).toBe(true)
  expect(seed.context.question).toBeNull()
  expect(seed.context.item).toMatchObject({ title: "decide", priority: 0 })
  expect(seed.context.related).toEqual([])
  expect(seed.context.item).not.toHaveProperty("comments_count")
  expect(seed.context.item).not.toHaveProperty("version")
  expect(seed.context).toMatchObject({ reason: null, chats: [] })
  expect(seed.context.agent === null || !("presence" in seed.context.agent)).toBe(true)
})

test("chat readers lose access with membership, idle chats are stopped, launcher exits end or fail chats, and retention purges message copies", () => {
  const { w, item } = lane()
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  const chat = w.call(bob, "obj_chat_start", { item: item.id })
  expect(w.obj.chatReader(bob, chat.id)).toBe(true)
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", remove: true })
  expect(w.obj.chatReader(bob, chat.id)).toBe(false)
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.obj.chatFailed(chat.id, "the launcher exited 1")
  expect(w.call(bob, "obj_chats", { item: item.id }).chats[0]).toMatchObject({ state: "failed" })
  const idle = w.call(bob, "obj_chat_start", { item: item.id })
  w.clock.now += 7 * 3_600_000
  w.obj.sweepChats()
  expect(w.chatsEnded).toContain(idle.id)
  w.call(w.human, "obj_space_update", { space: "scp", set: { settings: { chat_retention_days: 1 } } })
  w.clock.now += 2 * 86_400_000
  w.obj.sweepChats()
  expect(w.purged).toContain(`chat:${idle.id}`)
})

test("the host's report methods are the host's alone and never batched, and an item subscription replays its recent events", () => {
  const { w, item } = lane()
  expect(err(() => w.call(w.human, "obj_ask_sent", { comment: "c", message: "m" }))).toBe("unauthorized")
  expect(err(() => w.call(w.human, "obj_batch", { ops: [{ method: "obj_answered", params: { message: "m", from: "x" } }] }))).toBe("invalid_params")
  const sub = w.call(w.human, "obj_subscribe", { topic: `local/#obj.scp.${item.short_id.split("-")[1]}`, replay: 3 })
  expect(sub.subscribed).toBe(true)
  expect(sub.events.length).toBeGreaterThan(0)
})

test("a retried ask returns its first result marked duplicate, and an ask cannot run in a batch", () => {
  const { w, item } = lane()
  w.endpoints.set("ep_w", ep({ presence: "online" }))
  const first = w.call(w.human, "obj_ask", { item: item.id, text: "A or B?", client_id: "ask-1" })
  expect(first.send).toBeDefined()
  w.obj.askSent(first.ask.id, { message: "msg_1" })
  w.obj.idemStore("ep_human", "ask-1", { ask: first.ask, message: "msg_1", pending: true })
  expect(w.call(w.human, "obj_ask", { item: item.id, text: "A or B?", client_id: "ask-1" })).toMatchObject({ duplicate: true, message: "msg_1" })
  expect(err(() => w.call(w.human, "obj_batch", { ops: [{ method: "obj_ask", params: { item: item.id, text: "x" } }] }))).toBe("invalid_params")
})

test("a repeated client_id answers nothing once its caller no longer sees the space", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const made = w.call(bob, "obj_create", { space: "scp", kind: "issue", title: "secret", body: "hidden", client_id: "k-rev" })
  expect(w.call(bob, "obj_create", { space: "scp", kind: "issue", title: "secret", body: "hidden", client_id: "k-rev" }).id).toBe(made.id)
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", remove: true })
  expect(err(() => w.call(bob, "obj_create", { space: "scp", kind: "issue", title: "secret", body: "hidden", client_id: "k-rev" }))).toBe("not_found")
})

test("the broker that launched a chat reports its running launcher's exit with the launch token, and a forgotten turn can be sent again", () => {
  const { w, item } = lane()
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  const chat = w.call(bob, "obj_chat_start", { item: item.id })
  const launcher = w.agent(`ep_${chat.endpoint}`)
  w.endpoints.set(`ep_${chat.endpoint}`, ep())
  const token = w.chatsStarted[0]!.token
  w.call(launcher, "obj_chat_state", { chat: chat.id, state: "ready", token })
  const turn = w.call(bob, "obj_chat_send", { chat: chat.id, text: "why?", client_id: "t1" })
  w.obj.chatUnsend(chat.id, turn.seq)
  w.obj.idemStore("ep_bob", "t1", null)
  expect(w.call(bob, "obj_chat_send", { chat: chat.id, text: "why?", client_id: "t1" })).not.toHaveProperty("duplicate")
  expect(err(() => w.call(w.human, "obj_chat_state", { chat: chat.id, state: "failed", token: "forged", clean: true }))).toBe("not_found")
  w.call(w.human, "obj_chat_state", { chat: chat.id, state: "failed", reason: "the launcher exited", token, clean: true })
  expect(w.call(bob, "obj_chats", { item: item.id }).chats[0]).toMatchObject({ id: chat.id, state: "ended" })
})

test("a space reads its pull requests from gh only when its pr_source says so", () => {
  const { w } = seeded()
  expect(w.call(w.human, "obj_spaces", { space: "scp" }).spaces[0].settings.pr_source).toBeNull()
  w.call(w.human, "obj_space_update", { space: "scp", set: { settings: { pr_source: "gh" } } })
  expect(w.call(w.human, "obj_spaces", { space: "scp" }).spaces[0].settings.pr_source).toBe("gh")
  w.call(w.human, "obj_space_update", { space: "scp", set: { settings: { pr_source: null } } })
  expect(w.call(w.human, "obj_spaces", { space: "scp" }).spaces[0].settings.pr_source).toBeNull()
  expect(err(() => w.call(w.human, "obj_space_update", { space: "scp", set: { settings: { pr_source: "gitlab" } } }))).toBe("invalid_params")
})

test("a no-op update and a chat turn under a client_id answer nothing once the caller lost the space", () => {
  const { w, item } = lane()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const short = w.call(w.human, "obj_get", { item: item.id }).short_id
  w.call(bob, "obj_update", { item: short, set: {}, client_id: "noop" })
  const chat = w.call(bob, "obj_chat_start", { item: item.id })
  w.endpoints.set(`ep_${chat.endpoint}`, ep())
  w.call(w.agent(`ep_${chat.endpoint}`), "obj_chat_state", { chat: chat.id, state: "ready", token: w.chatsStarted.at(-1)!.token })
  w.call(bob, "obj_chat_send", { chat: chat.id, text: "hi", client_id: "turn" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", remove: true })
  expect(err(() => w.call(bob, "obj_update", { item: short, set: {}, client_id: "noop" }))).toBe("not_found")
  expect(err(() => w.call(bob, "obj_chat_send", { chat: chat.id, text: "hi", client_id: "turn" }))).toBe("not_found")
})

test("a chat seed as of an earlier event has that event's state category and no later question or lifecycle times", () => {
  const { w, item } = lane()
  const first = w.call(w.human, "obj_events", { space: "scp", item: item.id }).events[0].seq
  w.call(w.human, "obj_update", { item: item.id, set: { state: "in_review" } })
  w.call(w.human, "obj_update", { item: item.id, set: { state: "done" } })
  w.call(w.human, "obj_update", { item: item.id, set: { state: "in_review" } })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call({ principal: "ep_bob", kind: "human", steward: false }, "obj_chat_start", { item: item.id, at: first })
  const seed = JSON.parse(w.chatsStarted.at(-1)!.seed).context
  expect(seed.item.state_category).not.toBe("started")
  expect(seed.item).not.toHaveProperty("completed_at")
  expect(seed.question).toBeNull()
})

test("a batch of no-op updates and a topic subscription under a client_id answer nothing once the caller lost the space", () => {
  const { w, item } = lane()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const batch = { ops: [{ method: "obj_update", params: { item: item.id, set: {} } }], client_id: "b-noop" }
  w.call(bob, "obj_batch", batch)
  const sub = { topic: "local/#obj.scp", on: true, replay: true, client_id: "sub" }
  w.call(bob, "obj_subscribe", sub)
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", remove: true })
  expect(err(() => w.call(bob, "obj_batch", batch))).toBe("not_found")
  expect(err(() => w.call(bob, "obj_subscribe", sub))).toBe("not_found")
})

test("a chat seed as of an earlier event names the agent of that time, and no category for a state since removed", () => {
  const { w, item } = lane()
  w.call(w.human, "obj_put", { type: "state", space: "scp", name: "Parked", category: "started", position: 99 })
  const parked = w.call(w.human, "obj_records", { type: "state", space: "scp" }).records.find((x: { name: string }) => x.name === "Parked")
  w.call(w.human, "obj_update", { item: item.id, set: { state: parked.id } })
  const at = w.call(w.human, "obj_events", { space: "scp", item: item.id }).events.at(-1).seq
  w.call(w.human, "obj_update", { item: item.id, set: { state: "todo", agent: "ep_lead" } })
  w.call(w.human, "obj_rm", { type: "state", space: "scp", id: parked.id, move_to: "todo" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call(w.human, "obj_update", { item: item.id, set: { agent: "ep_w" } })
  w.call({ principal: "ep_bob", kind: "human", steward: false }, "obj_chat_start", { item: item.id, at })
  const seed = JSON.parse(w.chatsStarted.at(-1)!.seed).context
  expect(seed.item.state).toBe(parked.id)
  expect(seed.item).not.toHaveProperty("state_category")
  expect(Object.keys(seed.principals)).not.toContain("ep_lead")
})

test("a grok lane's side chat runs seeded, and a bound launcher reads the chat's state from its report", () => {
  const { w, item } = lane()
  w.endpoints.set("ep_w", ep({ harness: "grok" }))
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  expect(err(() => w.call(bob, "obj_chat_start", { item: item.id, mode: "fork" }))).toBe("invalid_params")
  const chat = w.call(bob, "obj_chat_start", { item: item.id })
  expect(chat).toMatchObject({ mode: "seeded" })
  const launcher = w.agent(`ep_${chat.endpoint}`)
  w.endpoints.set(`ep_${chat.endpoint}`, ep())
  const token = w.chatsStarted.at(-1)!.token
  expect(w.call(launcher, "obj_chat_state", { chat: chat.id, state: "ready", token })).toEqual({ state: "ready" })
  w.call(bob, "obj_chat_end", { chat: chat.id })
  expect(w.call(launcher, "obj_chat_state", { chat: chat.id, state: "ready", token })).toEqual({ state: "ended" })
})

test("a chat seed at a hand-back keeps the lane that handed back and its open question", () => {
  const { w, worker, item } = lane()
  w.call(worker, "obj_put", { type: "comment", item: item.id, kind: "question", body: "A or B?" })
  w.obj.release("ep_w")
  const at = w.call(w.human, "obj_events", { space: "scp", item: item.id }).events.at(-1).seq
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call({ principal: "ep_bob", kind: "human", steward: false }, "obj_chat_start", { item: item.id, at })
  const seed = JSON.parse(w.chatsStarted.at(-1)!.seed).context
  expect(seed.question).toMatchObject({ text: "A or B?", by: "ep_w" })
})

test("a batch that repeats an op's own client_id keeps that op's spaces, so the batch answers nothing once the caller lost them", () => {
  const { w, item } = lane()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const op = { method: "obj_update", params: { item: item.id, set: {}, client_id: "inner" } }
  w.call(bob, "obj_batch", { ops: [op] })
  w.call(bob, "obj_batch", { ops: [op], client_id: "outer" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", remove: true })
  expect(err(() => w.call(bob, "obj_batch", { ops: [op], client_id: "outer" }))).toBe("not_found")
})

test("a launcher's retried reply under its client_id answers the first seq and is stored once", () => {
  const { w, item } = lane()
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  const chat = w.call(bob, "obj_chat_start", { item: item.id })
  const launcher = w.agent(`ep_${chat.endpoint}`)
  w.endpoints.set(`ep_${chat.endpoint}`, ep())
  w.call(launcher, "obj_chat_state", { chat: chat.id, state: "ready", token: w.chatsStarted.at(-1)!.token })
  const first = w.call(launcher, "obj_chat_reply", { chat: chat.id, text: "because", client_id: `${chat.id}:msg_1` })
  expect(w.call(launcher, "obj_chat_reply", { chat: chat.id, text: "because", client_id: `${chat.id}:msg_1` })).toEqual(first)
  expect(w.call(bob, "obj_chat_messages", { chat: chat.id }).messages).toHaveLength(1)
})

test("a batch ending a chat answers nothing once the caller lost the space, with or without an inner client_id", () => {
  const { w, item } = lane()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const chat = w.call(bob, "obj_chat_start", { item: item.id })
  w.call(bob, "obj_chat_end", { chat: chat.id })
  const plain = { ops: [{ method: "obj_chat_end", params: { chat: chat.id } }], client_id: "outer-plain" }
  const fresh = { ops: [{ method: "obj_chat_end", params: { chat: chat.id, client_id: "inner-fresh" } }], client_id: "outer-fresh" }
  const cachedOp = { method: "obj_chat_end", params: { chat: chat.id, client_id: "inner-cached" } }
  w.call(bob, "obj_batch", { ops: [cachedOp] })
  const cached = { ops: [cachedOp], client_id: "outer-cached" }
  for (const b of [plain, fresh, cached]) w.call(bob, "obj_batch", b)
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", remove: true })
  for (const b of [plain, fresh, cached]) expect(err(() => w.call(bob, "obj_batch", b))).toBe("not_found")
})

test("an unsent turn keeps its seq, so a repeated unsend never takes a later turn", () => {
  const { w, item } = lane()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const chat = w.call(bob, "obj_chat_start", { item: item.id })
  const launcher = w.agent(`ep_${chat.endpoint}`)
  w.endpoints.set(`ep_${chat.endpoint}`, ep())
  w.call(launcher, "obj_chat_state", { chat: chat.id, state: "ready", token: w.chatsStarted.at(-1)!.token })
  const system = { principal: "system", kind: "human" as const, steward: true }
  const first = w.call(bob, "obj_chat_send", { chat: chat.id, text: "one" })
  w.call(system, "obj_chat_unsend", { chat: chat.id, seq: String(first.seq) })
  const second = w.call(bob, "obj_chat_send", { chat: chat.id, text: "two" })
  expect(second.seq).toBe(2)
  w.obj.chatSent(chat.id, second.seq)
  w.obj.chatUnsend(chat.id, first.seq)
  expect(w.call(bob, "obj_chat_messages", { chat: chat.id, after: 1 })).toMatchObject({ messages: [{ seq: 2, text: "two" }], next: 2 })
  expect(w.call(bob, "obj_chat_messages", { chat: chat.id }).messages).toHaveLength(1)
})

test("a repeated ask_sent report never reopens an answered ask, and an expired ask takes no answer", () => {
  const { w, item } = lane()
  const r = w.call(w.human, "obj_ask", { item: item.id, text: "status?" })
  w.obj.askSent(r.ask.id, { message: "msg_1" })
  expect(w.obj.answered("msg_1", "ep_w", "first")).toBe(true)
  w.obj.askSent(r.ask.id, { message: "msg_1" })
  expect(w.obj.answered("msg_1", "ep_w", "second")).toBe(false)
  const late = w.call(w.human, "obj_ask", { item: item.id, text: "again?" })
  w.obj.askSent(late.ask.id, { message: "msg_2" })
  w.clock.now += 7 * 86_400_000 + 1
  expect(w.obj.answered("msg_2", "ep_w", "too late")).toBe(false)
  const answers = w.call(w.human, "obj_records", { type: "comment", item: item.id }).records.filter((c: { kind: string }) => c.kind === "answer")
  expect(answers).toHaveLength(1)
})

test("a guest who owns an item may ask its agent, but never wake it", () => {
  const { w } = lane()
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "guest" })
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  const mine = w.call(bob, "obj_create", { space: "scp", kind: "issue", title: "report" })
  expect(mine.owner).toBe("ep_bob")
  w.call(w.human, "obj_update", { item: mine.id, set: { agent: "ep_w" } })
  expect(w.call(bob, "obj_ask", { item: mine.id, text: "any news?" })).toMatchObject({ ask: { kind: "ask" }, send: { to: "ep_w" } })
  expect(err(() => w.call(bob, "obj_wake", { item: mine.id }))).toBe("scope_refused")
  const theirs = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "other", agent: "ep_w" })
  expect(err(() => w.call(bob, "obj_ask", { item: theirs.id, text: "hi" }))).toBe("scope_refused")
})

test("a guest agent with authority over the wake target may ask it, but never wake it", () => {
  const { w } = seeded()
  const sup = w.agent("ep_sup")
  w.agent("ep_wk")
  w.parents.set("ep_wk", "ep_sup")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_sup", role: "guest" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_wk", role: "member" })
  const item = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "work", agent: "ep_wk" })
  expect(w.call(sup, "obj_ask", { item: item.id, text: "status?" })).toMatchObject({ ask: { kind: "ask" }, send: { to: "ep_wk" } })
  expect(err(() => w.call(sup, "obj_wake", { item: item.id }))).toBe("scope_refused")
})

test("an agent may ask through its own item but never wake its own lane, fresh or not", () => {
  const { w, worker, item } = lane()
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_w", role: "member" })
  expect(w.call(worker, "obj_ask", { item: item.id, text: "note to self" })).toMatchObject({ send: { to: "ep_w" } })
  w.requests.length = 0
  expect(err(() => w.call(worker, "obj_wake", { item: item.id, fresh: true }))).toBe("scope_refused")
  expect(err(() => w.call(worker, "obj_wake", { item: item.id }))).toBe("scope_refused")
  expect(w.requests).toEqual([])
})

test("ask text is at most 16384 bytes", () => {
  const { w, item } = lane()
  const ask = (text: string) => err(() => w.call(w.human, "obj_ask", { item: item.id, text }))
  expect(ask("a".repeat(16_384))).toBe("ok")
  w.clock.now += 61_000
  expect(ask("€".repeat(5461))).toBe("ok")
  expect(ask("€".repeat(5462))).toBe("too_large")
  expect(ask("\u{1F600}".repeat(4096))).toBe("ok")
  expect(ask("\u{1F600}".repeat(8000))).toBe("too_large")
})

test("a hidden item reached twice counts once", () => {
  const { w, item } = lane()
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV", name: "private" })
  const hidden = w.call(w.human, "obj_create", { space: "priv", kind: "issue", title: "hidden" })
  for (const relation of ["blocks", "related"]) w.call(w.human, "obj_put", { type: "relation", item: hidden.id, relation, to: item.id })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  expect(w.call({ principal: "ep_bob", kind: "human", steward: false }, "obj_context", { item: item.id }).related_hidden).toBe(1)
})

test("an invalid context limit runs no upkeep", () => {
  const { w, item } = lane()
  w.call(w.human, "obj_space_update", { space: "scp", set: { cycles: { weeks: 1, starts_on: "2026-12-07" } } })
  const cycles = w.call(w.human, "obj_records", { type: "cycle", space: "scp" }).records
  w.call(w.human, "obj_update", { item: item.id, set: { cycle: cycles[0].id } })
  w.clock.now += 7 * 86_400_000
  const newest = () => w.call(w.human, "obj_events", { space: "scp", item: item.id }).events.at(-1).seq
  const before = newest()
  expect(err(() => w.call(w.human, "obj_context", { item: item.id, events: 0 }))).toBe("invalid_params")
  expect(newest()).toBe(before)
  const emitted = w.emitted
  w.call(w.human, "obj_context", { item: item.id })
  expect(w.emitted).toBeGreaterThan(emitted)
})

test("a chat seed leaves out a question asked after its event in the same millisecond", () => {
  const { w, worker, item } = lane()
  const at = w.call(w.human, "obj_events", { space: "scp", item: item.id }).events.at(-1).seq
  w.call(worker, "obj_put", { type: "comment", item: item.id, kind: "question", body: "later" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call({ principal: "ep_bob", kind: "human", steward: false }, "obj_chat_start", { item: item.id, at })
  expect(JSON.parse(w.chatsStarted.at(-1)!.seed).context.question).toBeNull()
})

test("a human comment in the same millisecond before a question does not answer it", () => {
  const { w, worker, item } = lane()
  w.call(w.human, "obj_put", { type: "comment", item: item.id, body: "earlier" })
  w.call(worker, "obj_put", { type: "comment", item: item.id, kind: "question", body: "A or B?" })
  expect(w.call(w.human, "obj_context", { item: item.id }).question).toMatchObject({ text: "A or B?" })
})

test("a chat seed shows principals without their live presence", () => {
  const { w, item } = lane()
  w.principals.set("ep_w", { ...w.principals.get("ep_w")!, presence: "online" })
  const at = w.call(w.human, "obj_events", { space: "scp", item: item.id }).events.at(-1).seq
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call({ principal: "ep_bob", kind: "human", steward: false }, "obj_chat_start", { item: item.id, at })
  const seed = JSON.parse(w.chatsStarted.at(-1)!.seed).context
  expect(seed.principals.ep_w).not.toHaveProperty("presence")
  expect(seed.agent.principal).not.toHaveProperty("presence")
})

test("a chat seed before a deleted lane's release and a later assignment still names that lane", () => {
  const { w } = lane()
  w.agent("ep_gone")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_gone", role: "member" })
  const gone = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "gone", agent: "ep_gone" })
  w.obj.release("ep_gone", "ep_lead")
  w.principals.set("ep_gone", { id: "ep_gone", kind: "agent", address: null, name: "gone" })
  const at = w.call(w.human, "obj_events", { space: "scp", item: gone.id }).events.at(-1).seq
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call(w.human, "obj_update", { item: gone.id, set: { agent: "ep_w" } })
  w.call(w.human, "obj_update", { item: gone.id, set: { agent: "ep_lead" } })
  w.endpoints.set("ep_gone", ep())
  w.call({ principal: "ep_bob", kind: "human", steward: false }, "obj_chat_start", { item: gone.id, at })
  expect(JSON.parse(w.chatsStarted.at(-1)!.seed).context.agent.principal).toMatchObject({ id: "ep_gone" })
})

test("a grant maps with the granter's own rights, never as a steward", () => {
  const w = world()
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV", name: "P", access: "private" })
  w.agent("ep_new")
  w.call(w.human, "obj_space_member", { space: "priv", principal: "ep_new", role: "member" })
  const item = w.call(w.human, "obj_create", { space: "priv", kind: "issue", title: "secret" })
  const system = { principal: "system", kind: "human" as const, steward: true }
  expect(w.call(system, "obj_grant_map", { granter: "ep_bob", endpoint: "ep_new", objective: { item: item.id } })).toBeNull()
  expect(w.call(system, "obj_grant_map", { granter: "ep_human", endpoint: "ep_new", objective: { item: item.id } }).item).toBe(item.id)
})

test("a kind-only grant maps under the granter's item only while the granter is still its agent", () => {
  const { w } = seeded()
  for (const id of ["ep_lead", "ep_new", "ep_other"]) {
    w.agent(id)
    w.call(w.human, "obj_space_member", { space: "scp", principal: id, role: "member" })
  }
  w.parents.set("ep_new", "ep_lead")
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p", agent: "ep_lead" })
  const system = { principal: "system", kind: "human" as const, steward: true }
  const map = { granter: "ep_lead", endpoint: "ep_new", objective: { kind: "issue" }, granter_item: p.id }
  const child = w.call(system, "obj_grant_map", map)
  expect(w.call(w.human, "obj_get", { item: child.item })).toMatchObject({ agent: "ep_new", parent: p.id })
  w.call(w.human, "obj_update", { item: p.id, set: { agent: "ep_other" } })
  expect(w.call(system, "obj_grant_map", map)).toBeNull()
})

test("a replayed space change shows the member list only to a caller still admin", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "admin" })
  const p = { space: "scp", set: { name: "Renamed" }, client_id: "k-roster" }
  expect(w.call(bob, "obj_space_update", p).members).toBeArray()
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  expect(w.call(bob, "obj_space_update", p)).not.toHaveProperty("members")
})

test("a project links the initiatives its references resolve to, once each", () => {
  const { w } = seeded()
  const ini = w.call(w.human, "obj_create", { space: "scp", kind: "initiative", title: "goal" })
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p", initiatives: [`${ini.id} `, " SCP-1 ", ini.id] })
  expect(w.call(w.human, "obj_get", { item: ini.id }).projects).toHaveLength(1)
  expect(w.call(w.human, "obj_get", { item: p.id }).initiatives).toEqual([ini.id])
})

test("saved views: a replayed edit needs the space, shared views need a human member, and cycle names are scanned", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const view = w.call(bob, "obj_put", { type: "view", space: "scp", name: "mine", shared: true })
  const edit = { type: "view", id: view.id, name: "renamed", client_id: "k-view" }
  expect(w.call(bob, "obj_put", edit).name).toBe("renamed")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "guest" })
  expect(err(() => w.call(bob, "obj_put", { type: "view", id: view.id, name: "again" }))).toBe("scope_refused")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", remove: true })
  expect(err(() => w.call(bob, "obj_put", edit))).toBe("not_found")
  const admin = w.agent("ep_admin")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_admin", role: "admin" })
  expect(err(() => w.call(admin, "obj_put", { type: "view", id: view.id, name: "taken" }))).toBe("scope_refused")
  expect(err(() => w.call(w.human, "obj_put", { type: "cycle", space: "scp", name: "scp_t_secret", starts_on: "2027-03-01", ends_on: "2027-03-07" }))).toBe(
    "secret_refused",
  )
})

test("a topic subscription follows its topic even beside an item, so a replay needs the topic's space", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV", name: "P", access: "private" })
  for (const space of ["scp", "priv"]) w.call(w.human, "obj_space_member", { space, principal: "ep_bob", role: "member" })
  w.call(w.human, "obj_create", { space: "priv", kind: "issue", title: "hidden" })
  const open = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "open" })
  const sub = { topic: "local/#obj.priv", item: open.id, replay: true, client_id: "k-mixed" }
  expect(w.call(bob, "obj_subscribe", sub).events.length).toBeGreaterThan(0)
  w.call(w.human, "obj_space_member", { space: "priv", principal: "ep_bob", remove: true })
  expect(err(() => w.call(bob, "obj_subscribe", sub))).toBe("not_found")
})

test("a label name two groups share resolves to the first by position", () => {
  const { w } = seeded()
  const g1 = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "g1" })
  const g2 = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "g2" })
  w.call(w.human, "obj_put", { type: "label", space: "scp", name: "x", parent: g2.id, position: 5 })
  const first = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "x", parent: g1.id, position: 1 })
  expect(w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "t", labels: ["x"] }).labels).toEqual([first.id])
})

test("a move takes a milestone and a slug of its destination", () => {
  const { w } = seeded()
  const p1 = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "one" })
  const p2 = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "two" })
  const m2 = w.call(w.human, "obj_put", { type: "milestone", item: p2.id, name: "m2" })
  const issue = w.call(w.human, "obj_create", { parent: p1.id, kind: "issue", title: "i" })
  expect(w.call(w.human, "obj_update", { item: issue.id, set: { parent: p2.id, milestone: m2.id } }).milestone).toBe(m2.id)
  const sub = w.call(w.human, "obj_create", { parent: p1.id, kind: "project", title: "sub" })
  w.call(w.human, "obj_create", { parent: p1.id, kind: "project", title: "taken", slug: "taken" })
  const moved = w.call(w.human, "obj_update", { item: sub.id, set: { slug: "taken", parent: null } })
  expect(moved.slug).toBe("taken")
})

test("upkeep a failing read committed still reaches live watchers", () => {
  const { w } = seeded()
  w.call(w.human, "obj_space_update", { space: "scp", set: { cycles: { weeks: 1, starts_on: "2026-12-07" } } })
  const cycles = w.call(w.human, "obj_records", { type: "cycle", space: "scp" }).records
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", cycle: cycles[0].id })
  w.clock.now += 7 * 86_400_000
  const before = w.emitted
  expect(err(() => w.call(w.human, "obj_get", { item: i.id, include: ["nothing"] }))).toBe("invalid_params")
  expect(w.emitted).toBeGreaterThan(before)
})

test("an initiative takes its projects' health when its own report is not newer", () => {
  const { w } = seeded()
  const ini = w.call(w.human, "obj_create", { space: "scp", kind: "initiative", title: "goal" })
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p", initiatives: [ini.id] })
  w.call(w.human, "obj_put", { type: "update", item: ini.id, health: "on_track", body: "fine" })
  w.call(w.human, "obj_put", { type: "update", item: p.id, health: "off_track", body: "late" })
  expect(w.call(w.human, "obj_get", { item: ini.id }).health).toBe("off_track")
})

test("a negated filter term keeps the items that lack the field", () => {
  const { w } = seeded()
  const dated = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "dated", due: "2026-12-10" })
  const undated = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "undated" })
  const ids = (filter: unknown) => w.call(w.human, "obj_items", { space: "scp", filter }).items.map((i: { id: string }) => i.id)
  expect(ids("-due:2026-12-10")).toEqual([undated.id])
  expect(ids({ not: { field: "due", op: "lt", value: "2026-12-11" } })).toEqual([undated.id])
  expect(ids({ not: { not: { field: "due", op: "eq", value: "2026-12-10" } } })).toEqual([dated.id])
})

test("a relative date over several spaces resolves in each item's own space time zone", () => {
  const { w } = seeded()
  const zones = ["Pacific/Kiritimati", "Pacific/Pago_Pago"]
  const now = w.clock.now
  const ids = zones.map((timezone, n) => {
    const slug = `tz${n}`
    w.call(w.human, "obj_space_create", { slug, key: `TZ${n}`, name: slug, timezone })
    return w.call(w.human, "obj_create", { space: slug, kind: "issue", title: slug, due: todayIn(timezone, now) }).id
  })
  const found = w.call(w.human, "obj_items", { filter: "due:today" }).items.map((i: { id: string }) => i.id)
  expect(found.sort()).toEqual([...ids].sort())
  const overdue = w.call(w.human, "obj_items", { filter: { field: "due", op: "lt", value: "today" } }).items
  expect(overdue).toEqual([])
})

test("a date filter across spaces in many time zones binds within Durable Object SQLite's parameter limit", () => {
  const w = world(doSql)
  const now = w.clock.now
  const zones = Intl.supportedValuesOf("timeZone").slice(0, 60)
  const today = new Set<string>()
  for (const [n, timezone] of zones.entries()) {
    w.call(w.human, "obj_space_create", { slug: `tz${n}`, key: `TZ${n}`, name: `tz${n}`, timezone })
    today.add(todayIn(timezone, now))
    w.call(w.human, "obj_create", { space: `tz${n}`, kind: "issue", title: `tz${n}`, due: todayIn(timezone, now) })
  }
  const day = [...today][0]!
  const onDay = zones.filter((tz) => todayIn(tz, now) === day).length
  expect(w.call(w.human, "obj_items", { filter: `due:${day}`, limit: 200 }).items).toHaveLength(onDay)
  expect(w.call(w.human, "obj_items", { filter: "due:today", limit: 200 }).items).toHaveLength(zones.length)
  expect(w.call(w.human, "obj_items", { filter: { field: "due", op: "in", value: ["-1d", "today"] }, limit: 200 }).items).toHaveLength(zones.length)
})

test("a filter of the most relative date conditions across time zones binds within Durable Object SQLite's parameter limit", () => {
  const w = world(doSql)
  const now = w.clock.now
  const ids = ["Pacific/Kiritimati", "Pacific/Pago_Pago"].map((timezone, n) => {
    w.call(w.human, "obj_space_create", { slug: `tz${n}`, key: `TZ${n}`, name: `tz${n}`, timezone })
    return w.call(w.human, "obj_create", { space: `tz${n}`, kind: "issue", title: `tz${n}`, due: todayIn(timezone, now) }).id
  })
  const ops = ["gte", "lte", "neq", "in", "nin"] as const
  const and = Array.from({ length: 63 }, (_, n) => {
    const op = ops[n % ops.length]!
    const value = op === "in" ? ["today", `-${n + 1}d`] : op === "nin" ? [`-${n + 1}d`] : op === "lte" ? `+${n}d` : `-${n + 1}d`
    return { field: "due", op, value }
  })
  const found = w.call(w.human, "obj_items", { filter: { and }, search: "tz", sort: [{ field: "due", dir: "asc" }] }).items.map((i: { id: string }) => i.id)
  expect(found.sort()).toEqual([...ids].sort())
})

test("the most relative date conditions with a full search query and a sort bind within Durable Object SQLite's parameter limit", () => {
  const w = world(doSql)
  const now = w.clock.now
  const words = Array.from({ length: 16 }, (_, n) => `word${String.fromCharCode(97 + n)}`)
  const ids = ["Pacific/Kiritimati", "Pacific/Pago_Pago"].map((timezone, n) => {
    w.call(w.human, "obj_space_create", { slug: `tz${n}`, key: `TZ${n}`, name: `tz${n}`, timezone })
    return w.call(w.human, "obj_create", { space: `tz${n}`, kind: "issue", title: `tz${n} ${words.join(" ")}`, due: todayIn(timezone, now) }).id
  })
  w.call(w.human, "obj_create", { space: "tz0", kind: "issue", title: words.slice(1).join(" "), due: todayIn("Pacific/Kiritimati", now) })
  const and = Array.from({ length: 63 }, (_, n) => ({ field: "due", op: "gte", value: `-${n + 1}d` }))
  const q = words.join(" ")
  const list = (extra: Record<string, unknown>) =>
    w.call(w.human, "obj_items", { filter: { and }, q, limit: 1, ...extra }) as { items: { id: string }[]; cursor: string | null }
  const first = list({ sort: [{ field: "due", dir: "asc" }] })
  const second = list({ sort: [{ field: "due", dir: "asc" }], cursor: first.cursor })
  expect([...first.items, ...second.items].map((i) => i.id).sort()).toEqual([...ids].sort())
  expect(
    list({ limit: 10 })
      .items.map((i) => i.id)
      .sort(),
  ).toEqual([...ids].sort())
})

test("filter edges: empty sets, needs_human false over items without a state, and archived only by its field", () => {
  const { w } = seeded()
  const issue = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "i" })
  const project = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p" })
  const ids = (filter: unknown) =>
    w
      .call(w.human, "obj_items", { space: "scp", filter })
      .items.map((x: { id: string }) => x.id)
      .sort()
  const all = [issue.id, project.id].sort()
  expect(ids({ field: "labels", op: "has_all", value: [] })).toEqual(all)
  expect(ids({ field: "members", op: "has_any", value: [] })).toEqual([])
  expect(ids({ field: "members", op: "nin", value: [] })).toEqual(all)
  expect(ids({ field: "members", op: "has_all", value: [] })).toEqual(all)
  expect(ids({ field: "needs_human", op: "eq", value: false })).toEqual(all)
  const gone = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "gone", ext_key: "archived" })
  w.call(w.human, "obj_update", { item: gone.id, set: { archived: true } })
  expect(ids({ field: "ext_key", op: "eq", value: "archived" })).toEqual([])
})

test("link meta is at most 2048 bytes, not characters", () => {
  const { w } = seeded()
  const item = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x" })
  expect(err(() => w.call(w.human, "obj_put", { type: "link", item: item.id, url: "https://example.com/a", meta: { t: "é".repeat(1100) } }))).toBe(
    "invalid_params",
  )
})

test("labels: no group under itself or under another group, the cap counts a label brought back, and a reused name never blocks archiving", () => {
  const w = world()
  w.call(w.human, "obj_space_create", { slug: "scp", key: "SCP", name: "SCP" })
  const g1 = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "g1" })
  const g2 = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "g2" })
  w.call(w.human, "obj_put", { type: "label", space: "scp", name: "child", parent: g1.id })
  expect(err(() => w.call(w.human, "obj_put", { type: "label", id: g2.id, parent: g2.id }))).toBe("invalid_params")
  expect(err(() => w.call(w.human, "obj_put", { type: "label", id: g1.id, parent: g2.id }))).toBe("invalid_params")
  const old = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "old" })
  w.call(w.human, "obj_rm", { type: "label", id: old.id })
  w.call(w.human, "obj_put", { type: "label", space: "scp", name: "old" })
  expect(w.call(w.human, "obj_rm", { type: "label", id: old.id })).toBeTruthy()
})

test("the last state of a category keeps its category", () => {
  const { w } = seeded()
  expect(err(() => w.call(w.human, "obj_put", { type: "state", space: "scp", id: "canceled", category: "completed" }))).toBe("invalid_params")
})

test("a record cursor of the wrong types is refused before any statement binds it", () => {
  const { w } = seeded()
  for (const cursor of [encodeCursor([true, "x"]), encodeCursor([[1], "x"]), encodeCursor([1, 2])])
    expect(err(() => w.call(w.human, "obj_records", { type: "label", space: "scp", cursor }))).toBe("invalid_params")
})

test("a link signal is only for a pr link", () => {
  const { w } = seeded()
  const item = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x" })
  for (const kind of [undefined, "doc"])
    expect(err(() => w.call(w.human, "obj_put", { type: "link", item: item.id, url: "https://example.com/d", kind, signal: "review" }))).toBe("invalid_params")
})

test("a string holding U+0000 or an unpaired surrogate is refused, keys and nested values too", () => {
  const { w } = seeded()
  for (const title of ["a\u0000b", "a\ud800b", "a\udc00"])
    expect(err(() => w.call(w.human, "obj_create", { space: "scp", kind: "issue", title }))).toBe("invalid_params")
  expect(err(() => w.call(w.human, "obj_items", { space: "scp", filter: { field: "title", op: "contains", value: "\u0000" } }))).toBe("invalid_params")
  expect(err(() => w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", ext: { "k\u0000": 1 } }))).toBe("invalid_params")
  expect(w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "ok 😀" }).title).toBe("ok 😀")
})

test("a timestamp parameter needs an RFC 3339 offset", () => {
  const { w } = seeded()
  for (const created_at of ["2026-12-01T10:00:00", "2026-12-01", "Dec 1 2026"])
    expect(err(() => w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "i", ext_key: "gh:1", created_at }))).toBe("invalid_params")
  const made = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "i", ext_key: "gh:1", created_at: "2026-12-01T11:00:00+01:00" })
  expect(made.created_at).toBe("2026-12-01T10:00:00.000Z")
  expect(err(() => w.call(w.human, "obj_inbox_mark", { all: true, snooze_until: "2099-01-01T00:00:00" }))).toBe("invalid_params")
  expect(err(() => w.call(w.human, "obj_items", { space: "scp", filter: { field: "created_at", op: "gt", value: "2026-12-01T00:00:00" } }))).toBe(
    "invalid_params",
  )
  expect(w.call(w.human, "obj_items", { space: "scp", filter: { field: "created_at", op: "gt", value: "2026-11-30T00:00:00Z" } }).items.length).toBe(1)
})

test("events and views never disclose an item outside the reader's read scope", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.agent("ep_lane")
  w.endpoints.set("ep_lane", { presence: "online" } as never)
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV", name: "P", access: "private" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_lane", role: "member" })
  const a = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "a", agent: "ep_lane" })
  w.call(bob, "obj_subscribe", { item: a.id })
  const b = w.call(w.human, "obj_create", { space: "priv", kind: "issue", title: "b" })
  const rel = w.call(w.human, "obj_put", { type: "relation", item: a.id, relation: "blocks", to: b.id })
  const related = (caller: ObjCaller) => w.call(caller, "obj_events", { space: "scp", item: a.id }).events.find((e: { type: string }) => e.type === "related")
  expect(related(bob)).toMatchObject({ changes: { relation: { to: { type: "blocks", to: { hidden: true } } } }, summary: "blocks an item you can't see" })
  expect(related(w.human)).toMatchObject({ changes: { relation: { to: { to: b.id } } }, summary: "blocks PRV-1" })
  expect(JSON.stringify(w.call(bob, "obj_events", { space: "scp" }))).not.toContain(b.id)
  expect(w.call(bob, "obj_inbox", {}).notifications[0].summary).toBe("blocks an item you can't see")
  expect(w.delivered.at(-1)!.text).toBe("SCP-1 blocks an item you can't see")
  expect(JSON.stringify(w.call(bob, "obj_subscribe", { topic: "local/#obj.scp", replay: true }))).not.toContain("PRV-1")
  expect(w.obj.eventFor(bob, related(w.human)).summary).toBe("blocks an item you can't see")
  w.call(w.human, "obj_rm", { type: "relation", id: rel.id })
  const gone = w.call(bob, "obj_events", { space: "scp", item: a.id }).events.find((e: { type: string }) => e.type === "unrelated")
  expect(gone).toMatchObject({ changes: { relation: { from: { to: { hidden: true } } } }, summary: "no longer blocks an item you can't see" })
  const ini = w.call(w.human, "obj_create", { space: "priv", kind: "initiative", title: "goal" })
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p" })
  w.call(w.human, "obj_update", { item: p.id, set: { initiatives: ["PRV-2"] } })
  expect(w.call(bob, "obj_get", { item: p.id }).initiatives).toEqual([])
  expect(w.call(w.human, "obj_get", { item: p.id }).initiatives).toEqual([ini.id])
  const linked = w.call(bob, "obj_events", { space: "scp", item: p.id }).events.at(-1)
  expect(linked.changes.initiatives.to).toEqual([{ hidden: true }])
})

test("setting a project's initiatives keeps the links its caller cannot read and never names them", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV", name: "P", access: "private" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const secret = w.call(w.human, "obj_create", { space: "priv", kind: "initiative", title: "secret" })
  const seen = w.call(w.human, "obj_create", { space: "scp", kind: "initiative", title: "seen" })
  const other = w.call(w.human, "obj_create", { space: "scp", kind: "initiative", title: "other" })
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p", initiatives: [secret.id, seen.id] })
  const view = w.call(bob, "obj_update", { item: p.id, set: { initiatives: [other.id] } })
  expect(view.initiatives).toEqual([other.id])
  expect(JSON.stringify(view)).not.toContain(secret.id)
  expect(w.call(bob, "obj_get", { item: p.id }).initiatives).toEqual([other.id])
  expect([...w.call(w.human, "obj_get", { item: p.id }).initiatives].sort()).toEqual([secret.id, other.id].sort())
  const changed = w.call(w.human, "obj_events", { space: "scp", item: p.id }).events.at(-1)
  expect(changed.changes.initiatives).toEqual({ from: [seen.id], to: [other.id] })
  expect(JSON.stringify(w.call(bob, "obj_events", { space: "scp", item: p.id }))).not.toContain(secret.id)
  w.call(bob, "obj_update", { item: p.id, set: { initiatives: [] } })
  expect(w.call(w.human, "obj_get", { item: p.id }).initiatives).toEqual([secret.id])
})

test("the 64-initiative cap counts the links a caller cannot read", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV", name: "P", access: "private" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const hidden = Array.from({ length: 64 }, (_, i) => w.call(w.human, "obj_create", { space: "priv", kind: "initiative", title: `h${i}` }).id)
  const seen = w.call(w.human, "obj_create", { space: "scp", kind: "initiative", title: "seen" })
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p", initiatives: hidden })
  expect(err(() => w.call(bob, "obj_update", { item: p.id, set: { initiatives: [seen.id] } }))).toBe("invalid_params")
  expect(w.call(w.human, "obj_get", { item: p.id }).initiatives).toHaveLength(64)
  w.call(bob, "obj_update", { item: p.id, set: { initiatives: [] } })
  expect(w.call(w.human, "obj_get", { item: p.id }).initiatives).toHaveLength(64)
})

test("removing a relation records unrelated on both ends, each redacted for its readers", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_create", { slug: "other", key: "OTH", name: "O", access: "private" })
  w.call(w.human, "obj_space_member", { space: "other", principal: "ep_bob", role: "member" })
  const a = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "a" })
  const b = w.call(w.human, "obj_create", { space: "other", kind: "issue", title: "b" })
  const rel = w.call(w.human, "obj_put", { type: "relation", item: a.id, relation: "blocks", to: b.id })
  expect(w.call(bob, "obj_get", { item: b.id }).blocked).toBe(true)
  w.call(w.human, "obj_rm", { type: "relation", id: rel.id })
  expect(w.call(bob, "obj_get", { item: b.id }).blocked).toBe(false)
  const events = w.call(bob, "obj_events", { space: "other", item: b.id }).events
  expect(events.find((e: { type: string }) => e.type === "unrelated")).toMatchObject({
    changes: { relation: { from: { type: "blocks", from: { hidden: true } }, to: null } },
    summary: "no longer blocked by an item you can't see",
  })
  expect(w.call(w.human, "obj_events", { space: "scp", item: a.id }).events.filter((e: { type: string }) => e.type === "unrelated")).toHaveLength(1)
})

test("upkeep that rolls back publishes nothing, a replay without recorded spaces is refused, and a cycle start is a real date", () => {
  const { w } = seeded()
  const sql = (w.obj as unknown as { sql: { all: (q: string, ...p: unknown[]) => unknown[] } }).sql
  w.call(w.human, "obj_space_update", { space: "scp", set: { cycles: { weeks: 1, starts_on: "2026-12-07" } } })
  const cycles = w.call(w.human, "obj_records", { type: "cycle", space: "scp" }).records
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", cycle: cycles[0].id })
  w.clock.now += 7 * 86_400_000
  sql.all(`CREATE TRIGGER fail_upkeep BEFORE UPDATE OF checked_on ON obj_spaces BEGIN SELECT RAISE(ABORT, 'disk gone'); END`)
  const before = w.emitted
  expect(() => w.call(w.human, "obj_spaces", { space: "scp" })).toThrow()
  expect(w.emitted).toBe(before)
  sql.all(`DROP TRIGGER fail_upkeep`)
  w.call(w.human, "obj_spaces", { space: "scp" })
  expect(w.emitted).toBeGreaterThan(before)
  expect(err(() => w.call(w.human, "obj_space_update", { space: "scp", set: { cycles: { weeks: 1, starts_on: "2000-99-99" } } }))).toBe("invalid_params")
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const p = { space: "scp", kind: "issue", title: "y", client_id: "k-null" }
  w.call(bob, "obj_create", p)
  sql.all(`UPDATE obj_idem SET spaces = NULL WHERE client_id = 'k-null'`)
  expect(err(() => w.call(bob, "obj_create", p))).toBe("not_found")
})

test("a topic retry depends only on the topic's space", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_create", { slug: "other", key: "OTH", name: "O" })
  for (const space of ["scp", "other"]) w.call(w.human, "obj_space_member", { space, principal: "ep_bob", role: "member" })
  const sub = { topic: "local/#obj.scp", space: "other", client_id: "k-topic" }
  w.call(bob, "obj_subscribe", sub)
  w.call(w.human, "obj_space_member", { space: "other", principal: "ep_bob", remove: true })
  expect(w.call(bob, "obj_subscribe", sub).subscribed).toBe(true)
})

test("a wake never reaches an agent that lost its role in the space, as the target or as the ancestor asked for a fresh lane", () => {
  const { w, item } = lane()
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p", agent: "ep_lead" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_lead", remove: true })
  const fresh = w.call(w.human, "obj_create", { parent: p.id, kind: "issue", title: "private plan" })
  w.requests.length = 0
  expect(w.call(w.human, "obj_wake", { item: fresh.id, fresh: true })).toMatchObject({ outcome: "fresh" })
  expect(w.call(w.human, "obj_wake", { item: item.id })).toMatchObject({ outcome: "fresh" })
  expect(w.requests).toEqual([])
})

test("a lane no longer in the space is never woken implicitly but its owner hears, and a removed member's unread count leaves the space out", () => {
  const { w, item } = lane()
  w.call(w.human, "obj_update", { item: item.id, set: { state: "in_review" } })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_lead", remove: true })
  w.requests.length = 0
  w.call(w.human, "obj_update", { item: item.id, set: { state: "todo" } })
  expect(w.requests).toEqual([])
  const notes = w.call(w.human, "obj_inbox", {}).notifications as { item: { id: string }; reason: string; summary: string }[]
  expect(notes.some((n) => n.item.id === item.id && n.reason === "review" && n.summary === "needs a fresh lane")).toBe(true)
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call(bob, "obj_subscribe", { item: item.id })
  w.call(w.human, "obj_update", { item: item.id, set: { title: "changed" } })
  expect(w.call(bob, "obj_inbox", {}).unread).toBe(1)
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", remove: true })
  expect(w.call(bob, "obj_inbox", {})).toMatchObject({ notifications: [], unread: 0 })
  expect(w.obj.unread("ep_bob")).toBe(0)
})

test("a new state goes after every existing one", () => {
  const { w } = seeded()
  w.call(w.human, "obj_put", { type: "state", space: "scp", id: "todo", position: 50 })
  const made = w.call(w.human, "obj_put", { type: "state", space: "scp", name: "Later" })
  expect(made.position).toBe(51)
})

test("a replayed chat end needs the chat rights it needed the first time", () => {
  const { w, item } = lane()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "admin" })
  const chat = w.call(w.human, "obj_chat_start", { item: item.id })
  const end = { chat: chat.id, client_id: "k-end" }
  w.call(bob, "obj_chat_end", end)
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  expect(err(() => w.call(bob, "obj_chat_end", end))).toBe("not_found")
})

test("a move that clears a descendant's milestone bumps its version and records the change", () => {
  const { w } = seeded()
  const p1 = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "one" })
  const p2 = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "two" })
  const m1 = w.call(w.human, "obj_put", { type: "milestone", item: p1.id, name: "m1" })
  const top = w.call(w.human, "obj_create", { parent: p1.id, kind: "issue", title: "top" })
  const sub = w.call(w.human, "obj_create", { parent: top.id, kind: "issue", title: "sub", milestone: m1.id })
  w.call(w.human, "obj_update", { item: top.id, set: { parent: p2.id } })
  const after = w.call(w.human, "obj_get", { item: sub.id })
  expect(after).toMatchObject({ milestone: null, version: sub.version + 1 })
  const last = w.call(w.human, "obj_events", { space: "scp", item: sub.id }).events.at(-1)
  expect(last).toMatchObject({ type: "updated", changes: { milestone: { from: m1.id, to: null } } })
})

test("a kind-only grant creates under the granter's objective only while the granter is the agent of that open item", () => {
  const { w } = seeded()
  const lead = w.agent("ep_lead")
  w.agent("ep_new")
  w.parents.set("ep_new", "ep_lead")
  for (const principal of ["ep_lead", "ep_new"]) w.call(w.human, "obj_space_member", { space: "scp", principal, role: "member" })
  const project = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p", agent: "ep_lead" })
  expect(w.obj.mapObjective(lead, "ep_new", { kind: "issue" }, "open", project.id)).toMatchObject({ short_id: "SCP-2" })
  w.call(w.human, "obj_update", { item: project.id, set: { status: "completed" } })
  expect(w.obj.mapObjective(lead, "ep_new", { kind: "issue" }, "late", project.id)).toBeNull()
  const other = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "q" })
  expect(w.obj.mapObjective(lead, "ep_new", { kind: "issue" }, "unassigned", other.id)).toBeNull()
  expect(w.call(w.human, "obj_items", { space: "scp", filter: { field: "parent", op: "not_null" } }).items).toHaveLength(1)
})

test("a failed native grant mapping rolls back alone, inside the host's transaction, and the claim goes on", () => {
  const { w } = seeded()
  const engine = w.obj as unknown as { tx: <T>(fn: () => T) => T; sql: { all: (q: string, ...p: unknown[]) => unknown[] } }
  w.agent("ep_new")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_new", role: "member" })
  const item = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x" })
  engine.sql.all(`CREATE TRIGGER fail_map BEFORE UPDATE OF agent ON obj_items BEGIN SELECT RAISE(ABORT, 'disk gone'); END`)
  const claimed = engine.tx(() => {
    const mapped = w.obj.mapObjective(w.human, "ep_new", { item: item.id }, "w", null)
    engine.sql.all(`UPDATE obj_spaces SET name = 'claimed' WHERE slug = 'scp'`)
    return mapped
  })
  expect(claimed).toBeNull()
  engine.sql.all(`DROP TRIGGER fail_map`)
  expect(w.call(w.human, "obj_get", { item: item.id }).agent).toBeNull()
  expect(w.call(w.human, "obj_spaces", { space: "scp" }).spaces[0].name).toBe("claimed")
})

test("contract answers: archived snooze, view sort over ranking, plain progress, record fields, shared view events, links and relations by id, overflowing numbers", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const watched = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "watched" })
  w.call(bob, "obj_subscribe", { item: watched.id })
  w.call(w.human, "obj_update", { item: watched.id, set: { title: "watched again" } })
  const note = w.call(bob, "obj_inbox", {}).notifications[0]
  w.call(bob, "obj_inbox_mark", { ids: [note.id], archived: true })
  expect(err(() => w.call(bob, "obj_inbox_mark", { ids: [note.id], snooze_until: "2099-01-01T00:00:00Z" }))).toBe("invalid_params")
  expect(w.call(bob, "obj_inbox_mark", { all: true, snooze_until: "2099-01-01T00:00:00Z" }).updated).toBe(0)

  const titled = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "zzz needle" })
  const bodied = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "aaa", body: "needle" })
  const view = w.call(w.human, "obj_put", { type: "view", space: "scp", name: "by title", sort: [{ field: "title", dir: "asc" }] })
  expect(w.call(w.human, "obj_items", { space: "scp", q: "needle" }).items.map((i: { id: string }) => i.id)).toEqual([titled.id, bodied.id])
  expect(w.call(w.human, "obj_items", { space: "scp", q: "needle", view: view.id }).items.map((i: { id: string }) => i.id)).toEqual([bodied.id, titled.id])

  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p" })
  for (const state of ["done", "todo", "todo"]) w.call(w.human, "obj_create", { parent: p.id, kind: "issue", title: "i", state })
  expect(w.call(w.human, "obj_get", { item: p.id }).rollup.progress).toBe(1 / 3)

  const label = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "bug" })
  expect(label).toMatchObject({ created_by: "ep_human", created_at: expect.any(String), updated_at: expect.any(String), archived_at: null })
  const cycle = w.call(w.human, "obj_put", { type: "cycle", space: "scp", starts_on: "2026-12-07", ends_on: "2026-12-13" })
  expect(cycle).toMatchObject({ created_by: "ep_human", archived_at: null })
  expect(cycle.rollup.history.map((h: { date: string }) => h.date)).toEqual(["2026-12-07", "2026-12-08", "2026-12-09"])

  const shared = w.call(w.human, "obj_put", { type: "view", space: "scp", name: "team", shared: true })
  w.call(w.human, "obj_rm", { type: "view", id: shared.id })
  const summaries = w.call(bob, "obj_events", { space: "scp" }).events.map((e: { summary: string }) => e.summary)
  expect(summaries).toContain("shared view team")
  expect(summaries).toContain("archived view team")
  expect(summaries).not.toContain("shared view by title")

  const link = w.call(w.human, "obj_put", { type: "link", item: watched.id, url: "https://example.com/a" })
  expect(w.call(w.human, "obj_put", { type: "link", id: link.id, title: "renamed" }).title).toBe("renamed")
  expect(err(() => w.call(w.human, "obj_put", { type: "link", id: link.id, url: "https://example.com/b" }))).toBe("invalid_params")
  w.call(w.human, "obj_put", { type: "link", id: link.id, archived: true })
  expect(w.call(w.human, "obj_get", { item: watched.id }).links_count).toBe(0)
  const rel = w.call(w.human, "obj_put", { type: "relation", item: titled.id, relation: "related", to: bodied.id })
  w.call(w.human, "obj_put", { type: "relation", id: rel.id, archived: true })
  expect(w.call(w.human, "obj_records", { type: "relation", item: titled.id }).records).toEqual([])
  w.call(w.human, "obj_put", { type: "relation", id: rel.id })
  expect(w.call(w.human, "obj_records", { type: "relation", item: titled.id }).records.length).toBe(1)

  expect(err(() => w.call(w.human, "obj_items", { space: "scp", filter: `estimate:${"9".repeat(400)}` }))).toBe("invalid_params")
})

test("round three: replays check every named space, hidden records by id, view and label edges, cursors, recent events, roles, slugs and the inbox", () => {
  const { w } = seeded()
  const sql = (w.obj as unknown as { sql: { all: (q: string, ...p: unknown[]) => unknown[] } }).sql
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV", name: "P", access: "private" })
  for (const space of ["scp", "priv"]) w.call(w.human, "obj_space_member", { space, principal: "ep_bob", role: "member" })
  const ini = w.call(w.human, "obj_create", { space: "priv", kind: "initiative", title: "goal" })
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p", initiatives: [ini.id] })
  const noop = { item: p.id, set: {}, client_id: "k-noop" }
  expect(w.call(bob, "obj_update", noop).initiatives).toEqual([ini.id])
  w.call(w.human, "obj_space_member", { space: "priv", principal: "ep_bob", remove: true })
  expect(err(() => w.call(bob, "obj_update", noop))).toBe("not_found")
  const legacy = { space: "scp", kind: "issue", title: "x", client_id: "k-legacy" }
  w.call(bob, "obj_create", legacy)
  sql.all(`UPDATE obj_idem SET spaces = '[]' WHERE client_id = 'k-legacy'`)
  expect(err(() => w.call(bob, "obj_create", legacy))).toBe("not_found")

  const a = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "a" })
  const b = w.call(w.human, "obj_create", { space: "priv", kind: "issue", title: "b" })
  const rel = w.call(w.human, "obj_put", { type: "relation", item: a.id, relation: "blocks", to: b.id })
  const message = (fn: () => unknown) => {
    try {
      fn()
    } catch (e) {
      return (e as Error).message
    }
    return "ok"
  }
  expect(message(() => w.call(bob, "obj_put", { type: "relation", id: rel.id }))).toBe(`no relation ${rel.id}`)
  const link = w.call(w.human, "obj_put", { type: "link", item: b.id, url: "https://example.com/p" })
  expect(message(() => w.call(bob, "obj_put", { type: "link", id: link.id, url: "https://example.com/o" }))).toBe(`no link ${link.id}`)

  const view = w.call(w.human, "obj_put", { type: "view", space: "scp", name: "team", shared: true })
  w.call(w.human, "obj_put", { type: "view", id: view.id, name: "my secret plan", shared: false })
  const history = JSON.stringify(w.call(w.human, "obj_events", { space: "scp" }))
  expect(history).toContain("stopped sharing view team")
  expect(history).not.toContain("my secret plan")
  const g1 = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "g1" })
  const g2 = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "g2" })
  const child = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "c", parent: g1.id })
  w.call(w.human, "obj_rm", { type: "label", id: child.id })
  w.call(w.human, "obj_put", { type: "label", id: g1.id, parent: g2.id })
  expect(err(() => w.call(w.human, "obj_put", { type: "label", id: child.id, archived: false }))).toBe("invalid_params")

  expect(err(() => w.call(w.human, "obj_items", { space: "scp", sort: [{ field: "title" }], cursor: encodeCursor(["a\u0000b", "obj_x"]) }))).toBe(
    "invalid_params",
  )
  expect(err(() => w.call(w.human, "obj_inbox", { cursor: encodeCursor([true, 1, "ntf_x"]) }))).toBe("invalid_params")
  const privId = w.call(w.human, "obj_spaces", { space: "priv" }).spaces[0].id
  expect(err(() => w.obj.recentEvents(bob, { space: privId }, 5))).toBe("not_found")

  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "admin" })
  const demoted = w.call(bob, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  expect(demoted.role).toBe("member")
  expect(demoted).not.toHaveProperty("members")
  const core = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "Core", slug: "core" })
  expect(w.call(w.human, "obj_update", { item: core.id, set: { slug: "core" } }).slug).toBe("core")
})

test("inbox marking takes only absolute times for before and snooze_until, and a seq for before", () => {
  const { w } = seeded()
  for (const p of [
    { all: true, read: true, before: "-1d" },
    { all: true, snooze_until: "-1h" },
    { all: true, snooze_until: "2026-12-10" },
  ])
    expect(err(() => w.call(w.human, "obj_inbox_mark", p))).toBe("invalid_params")
  expect(w.call(w.human, "obj_inbox_mark", { all: true, read: true, before: "2026-12-10T00:00:00+01:00" })).toEqual({ updated: 0 })
  expect(w.call(w.human, "obj_inbox_mark", { all: true, read: true, before: 5 })).toEqual({ updated: 0 })
  expect(w.call(w.human, "obj_inbox_mark", { all: true, snooze_until: "2026-12-11T00:00:00Z" })).toEqual({ updated: 0 })
})

test("an inbox page holds visible notifications, and a snoozed archived one stays hidden", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV", name: "P", access: "private" })
  for (const space of ["scp", "priv"]) w.call(w.human, "obj_space_member", { space, principal: "ep_bob", role: "member" })
  const seen = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "seen" })
  const hidden = w.call(w.human, "obj_create", { space: "priv", kind: "issue", title: "hidden" })
  for (const item of [seen, hidden]) w.call(bob, "obj_subscribe", { item: item.id })
  w.call(w.human, "obj_update", { item: seen.id, set: { title: "seen 2" } })
  w.clock.now += 1
  w.call(w.human, "obj_update", { item: hidden.id, set: { title: "hidden 2" } })
  w.call(w.human, "obj_space_member", { space: "priv", principal: "ep_bob", remove: true })
  const page = w.call(bob, "obj_inbox", { limit: 1 })
  expect(page.notifications.length).toBe(1)
  const note = page.notifications[0].id
  w.call(bob, "obj_inbox_mark", { ids: [note], snooze_until: "2099-01-01T00:00:00Z" })
  w.call(bob, "obj_inbox_mark", { ids: [note], archived: true })
  expect(w.call(bob, "obj_inbox", { archived: true }).notifications).toEqual([])
})

test("the first sent report of an ask wins, and a report past its window never reopens it", () => {
  const { w, item } = lane()
  const first = w.call(w.human, "obj_ask", { item: item.id, text: "A or B?" }).ask.id
  w.obj.askSent(first, { message: "msg_1" })
  w.obj.askSent(first, { message: "msg_2" })
  w.obj.askSent(first, { error: "late failure" })
  expect(w.obj.answered("msg_2", "ep_w", "B")).toBe(false)
  expect(JSON.stringify(w.call(w.human, "obj_records", { type: "comment", item: item.id }))).not.toContain("late failure")
  expect(w.obj.answered("msg_1", "ep_w", "A")).toBe(true)
  const second = w.call(w.human, "obj_ask", { item: item.id, text: "still there?" }).ask.id
  w.clock.now += 8 * 86_400_000
  w.obj.askSent(second, { message: "msg_3" })
  expect(w.obj.answered("msg_3", "ep_w", "yes")).toBe(false)
})

test("a replay re-applies what its caller may read now: a batch's roster, an unshared view", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "admin" })
  const batch = { ops: [{ method: "obj_space_update", params: { space: "scp", set: { description: "d" } } }], client_id: "k-batch" }
  expect(w.call(bob, "obj_batch", batch).results[0].members).toBeDefined()
  const view = w.call(w.human, "obj_put", { type: "view", space: "scp", name: "team", shared: true })
  const unshare = { type: "view", id: view.id, shared: false, client_id: "k-unshare" }
  w.call(bob, "obj_put", unshare)
  expect(err(() => w.call(bob, "obj_put", unshare))).toBe("not_found")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  expect(w.call(bob, "obj_batch", batch).results[0].members).toBeUndefined()
})

test("text that looks like an id is no dependency of a replay", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV", name: "Private" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call(w.human, "obj_space_member", { space: "priv", principal: "ep_bob", role: "member" })
  const hidden = w.call(w.human, "obj_create", { space: "priv", kind: "issue", title: "p" })
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "a" })
  const comment = { type: "comment", item: i.id, body: hidden.id, client_id: "k-text" }
  w.call(bob, "obj_put", comment)
  w.call(w.human, "obj_space_member", { space: "priv", principal: "ep_bob", remove: true })
  expect(err(() => w.call(bob, "obj_put", comment))).toBe("ok")
})

test("only a stored true shares a view, and sharing and archiving at once keeps the private name out of the space", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const sql = (w.obj as unknown as { sql: { all: (q: string, ...p: unknown[]) => unknown[] } }).sql
  for (const [name, flag] of [
    ["text", `"true"`],
    ["one", "1"],
    ["word", `"false"`],
  ] as const) {
    const view = w.call(w.human, "obj_put", { type: "view", space: "scp", name })
    sql.all(`UPDATE obj_records SET data = ? WHERE id = ?`, `{"owner":"ep_human","name":"${name}","shared":${flag}}`, view.id)
    expect(err(() => w.call(bob, "obj_put", { type: "view", id: view.id, name: "x" }))).toBe("not_found")
  }
  expect(w.call(bob, "obj_records", { type: "view", space: "scp" }).records).toEqual([])
  const secret = w.call(w.human, "obj_put", { type: "view", space: "scp", name: "my secret plan" })
  w.call(w.human, "obj_put", { type: "view", id: secret.id, name: "roadmap", shared: true, archived: true })
  const text = JSON.stringify(w.call(w.human, "obj_events", { space: "scp" }))
  expect(text).not.toContain("my secret plan")
  expect(text).toContain("archived view roadmap")
})

test("a chat seed from an earlier event lists only the initiatives its caller can read", () => {
  const { w } = lane()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV", name: "Private" })
  const ini = w.call(w.human, "obj_create", { space: "priv", kind: "initiative", title: "goal" })
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p", agent: "ep_w", initiatives: [ini.id] })
  const at = w.call(w.human, "obj_events", { space: "scp", item: p.id }).events.at(-1).seq
  w.call(w.human, "obj_update", { item: p.id, set: { initiatives: [] } })
  w.call(bob, "obj_chat_start", { item: p.id, at })
  expect(JSON.stringify(w.chatsStarted)).not.toContain(ini.id)
})

test("a chat seed from an earlier event keeps the initiative links a later writer could not see", () => {
  const { w } = lane()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV", name: "Private", access: "private" })
  const hidden = w.call(w.human, "obj_create", { space: "priv", kind: "initiative", title: "hidden" })
  const seen = w.call(w.human, "obj_create", { space: "scp", kind: "initiative", title: "seen" })
  const other = w.call(w.human, "obj_create", { space: "scp", kind: "initiative", title: "other" })
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p", agent: "ep_w", initiatives: [hidden.id, seen.id] })
  const at = w.call(w.human, "obj_events", { space: "scp", item: p.id }).events.at(-1).seq
  w.call(bob, "obj_update", { item: p.id, set: { initiatives: [other.id] } })
  w.call(w.human, "obj_chat_start", { item: p.id, at })
  const seed = JSON.parse(w.chatsStarted.at(-1)!.seed)
  expect([...seed.context.item.initiatives].sort()).toEqual([hidden.id, seen.id].sort())
})

test("a human chat turn shows, and reaches its watchers, only once the host sent it", () => {
  const { w, item } = lane()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const chat = w.call(bob, "obj_chat_start", { item: item.id })
  const launcher = w.agent(`ep_${chat.endpoint}`)
  w.endpoints.set(`ep_${chat.endpoint}`, ep())
  w.call(launcher, "obj_chat_state", { chat: chat.id, state: "ready", token: w.chatsStarted.at(-1)!.token })
  const system = { principal: "system", kind: "human" as const, steward: true }
  const failed = w.call(bob, "obj_chat_send", { chat: chat.id, text: "never sent" })
  expect(w.chatMessages).toEqual([])
  expect(w.call(bob, "obj_chat_messages", { chat: chat.id }).messages).toEqual([])
  w.call(system, "obj_chat_unsend", { chat: chat.id, seq: failed.seq })
  w.call(system, "obj_chat_sent", { chat: chat.id, seq: failed.seq })
  expect(w.chatMessages).toEqual([])
  const sent = w.call(bob, "obj_chat_send", { chat: chat.id, text: "sent" })
  w.call(system, "obj_chat_sent", { chat: chat.id, seq: sent.seq })
  w.call(system, "obj_chat_sent", { chat: chat.id, seq: sent.seq })
  expect(w.chatMessages.map((m) => m.message)).toMatchObject([{ seq: 2, from: "human", text: "sent" }])
  expect(w.call(bob, "obj_chat_messages", { chat: chat.id }).messages).toMatchObject([{ seq: 2, from: "human", text: "sent" }])
  expect(err(() => w.call(bob, "obj_chat_sent", { chat: chat.id, seq: sent.seq }))).toBe("unauthorized")
})

test("a human chat turn reaches its watchers only after the host's report of it commits", () => {
  const { w, item } = lane()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const chat = w.call(bob, "obj_chat_start", { item: item.id })
  const launcher = w.agent(`ep_${chat.endpoint}`)
  w.endpoints.set(`ep_${chat.endpoint}`, ep())
  w.call(launcher, "obj_chat_state", { chat: chat.id, state: "ready", token: w.chatsStarted.at(-1)!.token })
  const sent = w.call(bob, "obj_chat_send", { chat: chat.id, text: "sent" })
  const sql = (w.obj as unknown as { sql: Sql }).sql
  const commit = { fails: true }
  const obj = new Objectives(
    sql,
    (fn) => {
      sql.all("SAVEPOINT host_tx")
      try {
        const out = fn()
        if (commit.fails) throw new Error("the commit failed")
        sql.all("RELEASE host_tx")
        return out
      } catch (error) {
        sql.all("ROLLBACK TO host_tx")
        sql.all("RELEASE host_tx")
        throw error
      }
    },
    (w.obj as unknown as { host: ObjHost }).host,
  )
  const system = { principal: "system", kind: "human" as const, steward: true }
  expect(() => obj.call(system, "obj_chat_sent", { chat: chat.id, seq: sent.seq })).toThrow("the commit failed")
  expect(w.chatMessages).toEqual([])
  expect(w.call(bob, "obj_chat_messages", { chat: chat.id }).messages).toEqual([])
  commit.fails = false
  obj.call(system, "obj_chat_sent", { chat: chat.id, seq: sent.seq })
  expect(w.chatMessages.map((m) => m.message)).toMatchObject([{ seq: sent.seq, from: "human", text: "sent" }])
})

test("archived items are never open, a sort names each field once, and a cursor past 4 KiB is refused", () => {
  const { w, item } = lane()
  w.call(w.human, "obj_update", { item: item.id, set: { due: "2020-01-01" } })
  w.call(w.human, "obj_update", { item: item.id, set: { archived: true } })
  expect(w.obj.objectiveOpen(item.id, "ep_w")).toBe(false)
  expect(w.call(w.human, "obj_get", { item: item.id }).overdue).toBe(false)
  expect(w.obj.release("ep_w")).toBe(0)
  expect(err(() => w.call(w.human, "obj_items", { space: "scp", sort: [{ field: "title" }, { field: "title", dir: "desc" }] }))).toBe("invalid_params")
  expect(err(() => w.call(w.human, "obj_items", { space: "scp", cursor: "A".repeat(4097) }))).toBe("invalid_params")
})

test("started_at is set on the first start, kept through completion, and cleared on a move back", () => {
  const { w } = seeded()
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "s" })
  const started = w.call(w.human, "obj_update", { item: i.id, set: { state: "in_progress" } }).started_at
  expect(started).not.toBeNull()
  w.clock.now += 1000
  expect(w.call(w.human, "obj_update", { item: i.id, set: { state: "done" } }).started_at).toBe(started)
  expect(w.call(w.human, "obj_update", { item: i.id, set: { state: "todo" } }).started_at).toBeNull()
})

test("a comment deleted at the epoch stays deleted", () => {
  const { w } = seeded()
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "a" })
  const c = w.call(w.human, "obj_put", { type: "comment", item: i.id, body: "secret" })
  w.clock.now = 0
  w.call(w.human, "obj_rm", { type: "comment", id: c.id })
  const before = w.call(w.human, "obj_events", { space: "scp", item: i.id }).events.length
  w.call(w.human, "obj_rm", { type: "comment", id: c.id })
  expect(w.call(w.human, "obj_events", { space: "scp", item: i.id }).events.length).toBe(before)
  expect(JSON.stringify(w.call(w.human, "obj_records", { type: "comment", item: i.id }))).not.toContain("secret")
  expect(err(() => w.call(w.human, "obj_put", { type: "comment", id: c.id, body: "again" }))).toBe("invalid_params")
})

test("a replayed inbox mark depends on its notifications' spaces", () => {
  const { w } = seeded()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV", name: "Private" })
  w.call(w.human, "obj_space_member", { space: "priv", principal: "ep_bob", role: "member" })
  const hidden = w.call(w.human, "obj_create", { space: "priv", kind: "issue", title: "p" })
  w.call(bob, "obj_subscribe", { item: hidden.id })
  w.call(w.human, "obj_update", { item: hidden.id, set: { title: "p 2" } })
  const note = w.call(bob, "obj_inbox", {}).notifications[0].id
  const mark = { ids: [note], read: true, client_id: "k-mark" }
  expect(w.call(bob, "obj_inbox_mark", mark).updated).toBe(1)
  w.call(w.human, "obj_space_member", { space: "priv", principal: "ep_bob", remove: true })
  expect(err(() => w.call(bob, "obj_inbox_mark", mark))).toBe("not_found")
})

test("a saved view's owner matches only as text", () => {
  const { w } = seeded()
  const sql = (w.obj as unknown as { sql: { all: (q: string, ...p: unknown[]) => unknown[] } }).sql
  const view = w.call(w.human, "obj_put", { type: "view", name: "n" })
  sql.all(`UPDATE obj_records SET data = '{"owner":42,"name":"n"}' WHERE id = ?`, view.id)
  expect(w.call({ principal: "42", kind: "human", steward: false }, "obj_records", { type: "view" }).records).toEqual([])
})

test("a record's archived is a boolean", () => {
  const { w } = seeded()
  const label = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "l", archived: true })
  expect(err(() => w.call(w.human, "obj_put", { type: "label", id: label.id, archived: "no" }))).toBe("invalid_params")
  expect(w.call(w.human, "obj_records", { type: "label", space: "scp" }).records[0].archived_at).not.toBeNull()
})

test("every record put refuses a non-boolean archived before writing", () => {
  const { w } = seeded()
  const a = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "a" })
  const b = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "b" })
  for (const put of [
    { type: "link", item: a.id, url: "https://example.com/doc", archived: "true" },
    { type: "comment", item: a.id, body: "hi", archived: "true" },
    { type: "relation", item: a.id, relation: "blocks", to: b.id, archived: "true" },
    { type: "state", space: "scp", name: "Extra", category: "started", archived: "true" },
  ])
    expect(err(() => w.call(w.human, "obj_put", put))).toBe("invalid_params")
  for (const type of ["link", "comment", "relation"]) expect(w.call(w.human, "obj_records", { type, item: a.id }).records).toHaveLength(0)
  expect(w.call(w.human, "obj_spaces", { space: "scp" }).spaces[0].states.some((s: { name: string }) => s.name === "Extra")).toBe(false)
})

test("a cycle cadence that starts later makes only its upcoming cycles, and a manual future cycle leaves today's gap filled", () => {
  const { w } = seeded()
  w.call(w.human, "obj_space_create", { slug: "later", key: "LTR", name: "Later", cycles: { weeks: 1, starts_on: "2099-01-01", upcoming: 0 } })
  expect(w.call(w.human, "obj_records", { type: "cycle", space: "later" }).records).toEqual([])
  w.call(w.human, "obj_space_create", { slug: "two", key: "TWO", name: "Two", cycles: { weeks: 1, starts_on: "2099-01-01", upcoming: 2 } })
  expect(w.call(w.human, "obj_records", { type: "cycle", space: "two" }).records.length).toBe(2)
  w.call(w.human, "obj_space_create", { slug: "now", key: "NOW", name: "Now", cycles: { weeks: 1, starts_on: "2026-11-30", upcoming: 0 } })
  w.call(w.human, "obj_put", { type: "cycle", space: "now", starts_on: "2027-03-01", ends_on: "2027-03-07" })
  w.clock.now += 3 * 86_400_000
  const cycles = w.call(w.human, "obj_records", { type: "cycle", space: "now" }).records as { status: string }[]
  expect(cycles.some((c) => c.status === "current")).toBe(true)
})

test("a wake withholds only its own mutation's messages, and a sent-back item with no lane tells its owner", () => {
  const { w, item } = lane()
  w.delivered.length = 0
  w.call(w.human, "obj_batch", {
    ops: [
      { method: "obj_put", params: { type: "comment", item: item.id, body: "a plain note" } },
      { method: "obj_put", params: { type: "comment", item: item.id, body: "@w please look" } },
    ],
  })
  expect(w.delivered.filter((d) => d.to.includes("ep_w")).length).toBeGreaterThan(0)
  const lone = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "lone", state: "done" })
  w.call(w.human, "obj_update", { item: lone.id, set: { state: "todo" } })
  const notes = w.call(w.human, "obj_inbox", {}).notifications as { item: { id: string }; reason: string; summary: string }[]
  expect(notes.some((n) => n.item.id === lone.id && n.reason === "review" && n.summary === "needs a fresh lane")).toBe(true)
})

test("an active label's group is an active top-level label, named or not", () => {
  const { w } = seeded()
  const group = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "g" })
  const child = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "c", parent: group.id })
  w.call(w.human, "obj_rm", { type: "label", id: child.id })
  w.call(w.human, "obj_rm", { type: "label", id: group.id })
  expect(err(() => w.call(w.human, "obj_put", { type: "label", id: child.id, archived: false, parent: group.id }))).toBe("invalid_params")
  expect(err(() => w.call(w.human, "obj_put", { type: "label", space: "scp", name: "d", parent: group.id }))).toBe("invalid_params")
})

test("a saved text filter is held to the filter limits when it is saved", () => {
  const { w } = seeded()
  const text = Array.from({ length: 70 }, () => "state:todo").join(" ")
  expect(err(() => w.call(w.human, "obj_items", { space: "scp", filter: text }))).toBe("too_large")
  expect(err(() => w.call(w.human, "obj_put", { type: "view", space: "scp", name: "big", filter: text }))).toBe("too_large")
})

test("opaque view columns are no replay dependency, a legacy cache row is not_found before any hash check, and redaction leaves opaque data alone", () => {
  const { w } = seeded()
  const put = { type: "view", space: "scp", name: "cols", columns: ["chat_0000000000000000000000000"], client_id: "k-cols" }
  w.call(w.human, "obj_put", put)
  expect(err(() => w.call(w.human, "obj_put", put))).toBe("ok")
  const sql = (w.obj as unknown as { sql: { all: (q: string, ...p: unknown[]) => unknown[] } }).sql
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", client_id: "k-legacy" })
  sql.all(`UPDATE obj_idem SET spaces = '[]' WHERE client_id = 'k-legacy'`)
  expect(err(() => w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "other", client_id: "k-legacy" }))).toBe("not_found")
})

test("an inbox cursor holds a time, a seq and an id, nothing else", () => {
  const { w } = seeded()
  const bad = encodeCursor(["2026-01-01", 1, "ntf_x"])
  expect(err(() => w.call(w.human, "obj_inbox", { cursor: bad }))).toBe("invalid_params")
})

test("any record read or edit by id can be the day's first access and runs the upkeep", () => {
  const { w } = seeded()
  const sql = (w.obj as unknown as { sql: { all: (q: string, ...p: unknown[]) => { checked_on: string }[] } }).sql
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "a" })
  const label = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "l" })
  const day = () => new Date(w.clock.now).toISOString().slice(0, 10)
  const checked = () => sql.all(`SELECT checked_on FROM obj_spaces WHERE slug = 'scp'`)[0]!.checked_on
  w.clock.now += 86_400_000
  w.call(w.human, "obj_records", { type: "comment", item: i.id })
  expect(checked()).toBe(day())
  w.clock.now += 86_400_000
  w.call(w.human, "obj_put", { type: "label", id: label.id, color: "#000000" })
  expect(checked()).toBe(day())
})

test("a chat shows later replies but keeps next below the pending turn until it is sent", () => {
  const { w, item } = lane()
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const chat = w.call(bob, "obj_chat_start", { item: item.id })
  const launcher = w.agent(`ep_${chat.endpoint}`)
  w.endpoints.set(`ep_${chat.endpoint}`, ep())
  w.call(launcher, "obj_chat_state", { chat: chat.id, state: "ready", token: w.chatsStarted.at(-1)!.token })
  const turn = w.call(bob, "obj_chat_send", { chat: chat.id, text: "pending" })
  w.call(launcher, "obj_chat_reply", { chat: chat.id, text: "first reply" })
  w.call(launcher, "obj_chat_reply", { chat: chat.id, text: "second reply" })
  const replies = [
    { seq: 2, text: "first reply" },
    { seq: 3, text: "second reply" },
  ]
  const first = w.call(bob, "obj_chat_messages", { chat: chat.id })
  expect(first).toMatchObject({ messages: replies, next: 0 })
  w.obj.chatSent(chat.id, turn.seq)
  expect(w.call(bob, "obj_chat_messages", { chat: chat.id, after: first.next })).toMatchObject({
    messages: [{ seq: 1, text: "pending" }, ...replies],
    next: 3,
  })
})

test("removing a record names it", () => {
  const { w } = seeded()
  expect(() => w.call(w.human, "obj_rm", { type: "view" })).toThrow("id names the record to remove")
})

test("a fresh-lane request the host cannot store fails the wake instead of asking the next agent", () => {
  const { w } = lane()
  w.agent("ep_down")
  w.endpoints.set("ep_down", ep())
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_down", role: "member" })
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p", agent: "ep_lead" })
  const mid = w.call(w.human, "obj_create", { parent: p.id, kind: "issue", title: "mid", agent: "ep_down" })
  const leaf = w.call(w.human, "obj_create", { parent: mid.id, kind: "issue", title: "leaf", agent: "ep_w" })
  w.requests.length = 0
  expect(err(() => w.call(w.human, "obj_wake", { item: leaf.id, fresh: true }))).toBe("unavailable")
  expect(w.requests).toEqual([])
})

test("an implicit wake the host cannot store fails the change that triggered it", () => {
  const { w } = lane()
  w.agent("ep_down")
  w.endpoints.set("ep_down", ep({ presence: "hibernated", revivable: true }))
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_down", role: "member" })
  const item = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "sleepy", agent: "ep_down" })
  w.call(w.human, "obj_update", { item: item.id, set: { state: "done" } })
  expect(err(() => w.call(w.human, "obj_update", { item: item.id, set: { state: "todo" } }))).toBe("unavailable")
  expect(w.call(w.human, "obj_get", { item: item.id }).state).toBe("done")
})

test("fresh-lane review notifications keep the inbox within its cap", () => {
  const { w } = seeded()
  w.obj.limits.objInboxMax = 1
  for (const title of ["a", "b"]) {
    const item = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title })
    expect(w.call(w.human, "obj_wake", { item: item.id })).toMatchObject({ outcome: "fresh" })
  }
  const inbox = w.call(w.human, "obj_inbox", {})
  expect(inbox.notifications).toHaveLength(1)
  expect(inbox.notifications[0].summary).toBe("needs a fresh lane")
})

test("a fresh-lane review skips an owner who lost the space and leaves their inbox alone", () => {
  const { w } = seeded()
  w.obj.limits.objInboxMax = 1
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_create", { slug: "other", key: "OTH", name: "O" })
  for (const space of ["scp", "other"]) w.call(w.human, "obj_space_member", { space, principal: "ep_bob", role: "member" })
  const hidden = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "hidden", owner: "ep_bob" })
  w.call(w.human, "obj_create", { space: "other", kind: "issue", title: "seen", owner: "ep_bob" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", remove: true })
  expect(w.call(w.human, "obj_wake", { item: hidden.id })).toMatchObject({ outcome: "fresh" })
  expect(w.call(bob, "obj_inbox", {}).notifications).toHaveLength(1)
})

test("a large membership filter binds one parameter per list, so a saved view and a call filter together stay within the store's limits", () => {
  const { w } = seeded()
  const tree = { and: Array.from({ length: 60 }, (_, i) => ({ field: "members", op: "in", value: Array.from({ length: 500 }, (_, j) => `ep_${i}_${j}`) })) }
  const view = w.call(w.human, "obj_put", { type: "view", space: "scp", name: "big", filter: tree })
  expect(w.call(w.human, "obj_items", { space: "scp", view: view.id, filter: tree }).items).toEqual([])
})

test("an item cursor holds a number for a number key and text for a text key", () => {
  const { w } = seeded()
  expect(err(() => w.call(w.human, "obj_items", { space: "scp", cursor: encodeCursor(["2026-01-01", "obj_x"]) }))).toBe("invalid_params")
  expect(err(() => w.call(w.human, "obj_items", { space: "scp", cursor: encodeCursor([1, 2]) }))).toBe("invalid_params")
})

test("an unreadable stored record fails the read rather than answering it empty", () => {
  const { w } = seeded()
  const sql = (w.obj as unknown as { sql: { all: (q: string, ...p: unknown[]) => unknown[] } }).sql
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p" })
  const m = w.call(w.human, "obj_put", { type: "milestone", item: p.id, name: "m1" })
  w.call(w.human, "obj_put", { type: "label", space: "scp", name: "l" })
  sql.all(`UPDATE obj_records SET data = '{broken' WHERE id = ?`, m.id)
  expect(err(() => w.call(w.human, "obj_records", { type: "milestone", item: p.id }))).toBe("unavailable")
  sql.all(`UPDATE obj_records SET data = '{broken' WHERE type = 'label'`)
  expect(err(() => w.call(w.human, "obj_items", { space: "scp", filter: "label:l" }))).toBe("unavailable")
})

test("an initiative's replay depends on a linked project past the 1000-id cap", () => {
  const { w, space } = seeded()
  const { sql } = w
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV", name: "Private" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call(w.human, "obj_space_member", { space: "priv", principal: "ep_bob", role: "member" })
  const ini = w.call(w.human, "obj_create", { space: "scp", kind: "initiative", title: "goal" })
  // Fill the visible page with ids that sort before the private project.
  const ids = JSON.stringify(Array.from({ length: 1000 }, (_, i) => `obj_${String(i).padStart(25, "0")}`))
  sql.all(
    `INSERT INTO obj_items (id, space, number, kind, slug, title, body, status, state_cat, priority, prio_rank,
                           creator, path, depth, rank, created_at, updated_at, version)
     SELECT value, ?, key + 2, 'project', 'p' || key, 'p' || key, '', 'planned', 'unstarted', 0, 5,
            ?, '/' || value || '/', 0, substr(value, 5), ?, ?, 1 FROM json_each(?)`,
    space.id,
    w.human.principal,
    w.clock.now,
    w.clock.now,
    ids,
  )
  sql.all(`INSERT INTO obj_initiative_projects (initiative, project) SELECT ?, value FROM json_each(?)`, ini.id, ids)
  sql.all(`UPDATE obj_spaces SET next_number = next_number + 1000 WHERE id = ?`, space.id)
  const late = w.call(w.human, "obj_create", { space: "priv", kind: "project", title: "late", initiatives: [ini.id] })
  const noop = { item: ini.id, set: {}, client_id: "k-ini" }
  const first = w.call(bob, "obj_update", noop)
  expect(first.projects_truncated).toBe(true)
  expect(first.projects).toHaveLength(1000)
  expect(first.projects).not.toContain(late.id)
  expect(w.call(bob, "obj_update", noop)).toEqual(first)
  w.call(w.human, "obj_space_member", { space: "priv", principal: "ep_bob", remove: true })
  expect(err(() => w.call(bob, "obj_update", noop))).toBe("not_found")
})

test("a refused event callback stays queued in commit order and is published again, and five refusals running drop it", () => {
  const { w } = seeded()
  const before = w.emittedSeqs.length
  w.failEmits.left = 1
  const ops = [
    { method: "obj_create", params: { space: "scp", kind: "issue", title: "a" } },
    { method: "obj_create", params: { space: "scp", kind: "issue", title: "b" } },
  ]
  const first = w.call(w.human, "obj_batch", { ops, client_id: "k-batch" })
  expect(w.emittedSeqs.length).toBe(before)
  expect(w.call(w.human, "obj_batch", { ops, client_id: "k-batch" })).toEqual(first)
  const seqs = w.emittedSeqs.slice(before)
  expect(seqs).toHaveLength(2)
  expect(seqs[0]).toBeLessThan(seqs[1]!)
  w.failEmits.left = 5
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "c" })
  for (let i = 0; i < 4; i++) w.call(w.human, "obj_items", { space: "scp" })
  expect(w.emittedSeqs.length).toBe(before + 2)
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "d" })
  expect(w.emittedSeqs.length).toBe(before + 3)
})

test("a message the host cannot enlist fails the change as unavailable", () => {
  const { w, item } = lane()
  expect(err(() => w.call(w.human, "obj_put", { type: "comment", item: item.id, body: "undeliverable" }))).toBe("unavailable")
  expect(w.call(w.human, "obj_records", { type: "comment", item: item.id }).records).toEqual([])
})

test("a chat seed keeps a question whose id a later record's id only contains", () => {
  const { w, worker, item } = lane()
  const sql = (w.obj as unknown as { sql: { all: (q: string, ...p: unknown[]) => unknown[] } }).sql
  const question = w.call(worker, "obj_put", { type: "comment", item: item.id, kind: "question", body: "A or B?" })
  const at = w.call(w.human, "obj_events", { space: "scp", item: item.id }).events.at(-1).seq
  const later = w.call(w.human, "obj_put", { type: "comment", item: item.id, body: "later" })
  sql.all("UPDATE obj_comments SET id = ? WHERE id = ?", `${question.id}x`, later.id)
  sql.all("UPDATE obj_events SET record = replace(record, ?, ?) WHERE item = ?", later.id, `${question.id}x`, item.id)
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call({ principal: "ep_bob", kind: "human", steward: false }, "obj_chat_start", { item: item.id, at })
  expect(JSON.parse(w.chatsStarted.at(-1)!.seed).context.question).toMatchObject({ text: "A or B?", comment: question.id })
})

test("every relative condition of a filter measures from one instant", () => {
  const { w } = seeded()
  const created = w.clock.now
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "an hour ago" })
  let reads = 0
  const now = spyOn(Date, "now").mockImplementation(() => created + 3_600_000 + 7_200_000 * reads++)
  try {
    const page = w.call(w.human, "obj_items", {
      space: "scp",
      filter: {
        and: [
          { field: "created_at", op: "gte", value: "-1h" },
          { field: "created_at", op: "lt", value: "-1h" },
        ],
      },
    })
    expect(page.items).toEqual([])
  } finally {
    now.mockRestore()
  }
})

test("an excerpt cut inside a supplementary character ends before it, never on half a surrogate pair", () => {
  const { w } = seeded()
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "cut", body: `${"a".repeat(199)}\u{1F600}z` })
  const items = w.call(w.human, "obj_items", { view: "my" }).items
  expect(items[0].excerpt).toBe("a".repeat(199))
  expect(cut("ab\u{1F600}c", 3)).toBe("ab")
  expect(cut("ab\u{1F600}c", 4)).toBe("ab\u{1F600}")
})

test("external entries: ext_key is the key entry, others are unique per space and system, writes check if_version", () => {
  const { w } = seeded()
  w.call(w.human, "obj_space_create", { slug: "ops", key: "OPS" })
  const a = w.call(w.human, "obj_create", {
    space: "scp",
    kind: "issue",
    title: "a",
    ext_key: "ledger:1",
    external: { tracker: { id: "LIN-1", url: "https://tracker.example/issue/LIN-1", synced_at: "2026-12-09T13:00:00+01:00" } },
  })
  expect(a.external).toEqual({
    key: { id: "ledger:1" },
    tracker: { id: "LIN-1", url: "https://tracker.example/issue/LIN-1", synced_at: "2026-12-09T12:00:00.000Z" },
  })
  expect(Object.keys(a.external)).toEqual(["key", "tracker"])
  const b = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "b", external: { key: { id: "ledger:2" } } })
  expect(b.ext_key).toBe("ledger:2")
  expect(err(() => w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "c", external: { tracker: { id: "LIN-1" } } }))).toBe("invalid_params")
  expect(w.call(w.human, "obj_create", { space: "ops", kind: "issue", title: "c", external: { tracker: { id: "LIN-1" } } }).external.tracker.id).toBe("LIN-1")
  expect(err(() => w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "c", external: { key: { id: "ledger:1" } } }))).toBe("invalid_params")
  expect(err(() => w.call(w.human, "obj_update", { item: b.id, set: { ext_key: "x", external: { key: { id: "y" } } } }))).toBe("invalid_params")
  for (const bad of [
    { Tracker: { id: "1" } },
    { tracker: { id: "" } },
    { tracker: { id: "x".repeat(257) } },
    { tracker: { id: "1", extra: true } },
    { tracker: { id: "1", url: "ftp://x" } },
    { tracker: { id: "1", synced_at: "2026-12-09T12:00:00" } },
    { tracker: { id: "1", synced_version: 3 } },
    { key: { id: "k", url: "https://x" } },
  ])
    expect(err(() => w.call(w.human, "obj_update", { item: b.id, set: { external: bad } }))).toBe("invalid_params")
  expect(err(() => w.call(w.human, "obj_update", { item: b.id, set: { external: { tracker: { id: "1", url: "https://x.test/?t=scp_t_secret" } } } }))).toBe(
    "secret_refused",
  )
  for (const bad of [Object.fromEntries(Array.from({ length: 17 }, (_, n) => [`s${n}`, { id: "1" }]))])
    expect(err(() => w.call(w.human, "obj_update", { item: b.id, set: { external: bad } }))).toBe("invalid_params")
  expect(err(() => w.call(w.human, "obj_update", { item: b.id, set: { external: { tracker: { id: "LIN-2" } } }, if_version: b.version + 1 }))).toBe("conflict")
  const b2 = w.call(w.human, "obj_update", { item: b.id, set: { external: { tracker: { id: "LIN-2", synced_version: "v7" } } }, if_version: b.version })
  expect(b2.version).toBe(b.version + 1)
  expect(b2.external).toEqual({ key: { id: "ledger:2" }, tracker: { id: "LIN-2", synced_version: "v7" } })
  expect(w.call(w.human, "obj_update", { item: b.id, set: { external: { tracker: { id: "LIN-2", synced_version: "v7" } } } }).version).toBe(b2.version)
  const b3 = w.call(w.human, "obj_update", { item: b.id, set: { external: { tracker: null, key: null } } })
  expect(b3.external).toEqual({})
  expect(b3.ext_key).toBeNull()
  const events = w.call(w.human, "obj_events", { space: "scp", item: b.id }).events
  const ext = events.filter((e: { type: string }) => e.type === "external")
  expect(ext.map((e: { changes: unknown }) => e.changes)).toEqual([
    { external: { from: {}, to: { tracker: { id: "LIN-2", synced_version: "v7" } } } },
    { external: { from: { tracker: { id: "LIN-2", synced_version: "v7" } }, to: {} } },
  ])
  expect(events.at(-2)).toMatchObject({ type: "updated", changes: { ext_key: { from: "ledger:2", to: null } } })
  w.agent("ep_worker")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_worker", role: "member" })
  w.call(w.human, "obj_update", { item: a.id, set: { agent: "ep_worker" } })
  const inbox = w.call(w.agent("ep_worker"), "obj_inbox", {}).notifications.length
  const sent = w.delivered.length
  w.call(w.human, "obj_update", { item: a.id, set: { external: { tracker: { id: "LIN-1", synced_version: "v2" } } } })
  expect(w.call(w.agent("ep_worker"), "obj_inbox", {}).notifications.length).toBe(inbox)
  expect(w.delivered.length).toBe(sent)
})

test("external filters, the text grammar and ext_key's old meaning", () => {
  const { w } = seeded()
  const a = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "a", ext_key: "ledger:4" })
  const b = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "b", external: { ledger: { id: "4" } } })
  const c = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "c", external: { gh: { id: "12" } } })
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "d" })
  const ids = (filter: unknown) =>
    w.call(w.human, "obj_items", { space: "scp", filter, sort: [{ field: "number", dir: "asc" }] }).items.map((i: ObjItemView) => i.id)
  expect(ids("ext:ledger:4")).toEqual([a.id, b.id])
  expect(ids({ field: "ext_key", op: "eq", value: "ledger:4" })).toEqual([a.id])
  expect(ids({ field: "external", op: "eq", value: "ledger:4" })).toEqual([b.id])
  expect(ids({ field: "external", op: "eq", value: "key:ledger:4" })).toEqual([a.id])
  expect(ids({ field: "external", op: "in", value: ["ledger:4", "gh:12"] })).toEqual([b.id, c.id])
  expect(ids({ field: "external", op: "has", value: "gh" })).toEqual([c.id])
  expect(ids({ field: "external", op: "has", value: "key" })).toEqual([a.id])
  expect(ids({ field: "external", op: "not_null" })).toEqual([a.id, b.id, c.id])
  expect(ids("-ext:gh:12 has:external")).toEqual([a.id, b.id])
  expect(err(() => ids({ field: "external", op: "eq", value: "nocolon" }))).toBe("invalid_params")
  expect(err(() => ids({ field: "external", op: "lt", value: "gh:1" }))).toBe("invalid_params")
  expect(parseObjQuery("ext:abc").filter).toEqual({ field: "ext_key", op: "eq", value: "abc" })
  expect(parseObjQuery("ext:tracker:A-1,gh:2").filter).toEqual({
    field: "external",
    op: "in",
    value: ["key:tracker:A-1", "key:gh:2", "tracker:A-1", "gh:2"],
  })
  expect(ids("-ext:ledger:4")).toEqual([c.id, w.call(w.human, "obj_get", { item: "SCP-4" }).id])
})

test("external lists fit the bind limit and ext terms keep their text", () => {
  const { w } = seeded()
  const long = "t".repeat(256)
  const zeros = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", ext_key: "0007" })
  const seven = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", ext_key: "7" })
  const longItem = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", external: { tracker: { id: long } } })
  const t1 = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", external: { tracker: { id: "T-1" } } })
  const ids = (filter: unknown) =>
    w.call(w.human, "obj_items", { space: "scp", filter, sort: [{ field: "number", dir: "asc" }] }).items.map((i: ObjItemView) => i.id)
  const list = (first: string) => [first, ...Array.from({ length: 499 }, (_, n) => `tracker:none-${n}`)]
  const wide = (op: string, first: string) => ({ and: Array.from({ length: 40 }, () => ({ field: "external", op, value: list(first) })) })
  expect(ids(wide("in", "tracker:T-1"))).toEqual([t1.id])
  expect(ids(wide("nin", "key:7"))).toEqual([zeros.id, longItem.id, t1.id])
  expect(ids("ext:0007")).toEqual([zeros.id])
  expect(ids("ext:7")).toEqual([seven.id])
  expect(ids("ext:0007,tracker:missing")).toEqual([zeros.id])
  expect(ids(`ext:tracker:${long}`)).toEqual([longItem.id])
  expect(ids({ field: "external", op: "eq", value: `tracker:${long}` })).toEqual([longItem.id])
})

test("a saved view lists its own space's items, and a view across spaces lists every space's", () => {
  const { w } = seeded()
  w.call(w.human, "obj_space_create", { slug: "ops", key: "OPS" })
  const a = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "a" })
  const b = w.call(w.human, "obj_create", { space: "ops", kind: "issue", title: "b" })
  const ids = (params: Record<string, unknown>) =>
    w.call(w.human, "obj_items", { ...params, sort: [{ field: "title", dir: "asc" }] }).items.map((i: ObjItemView) => i.id)
  const own = w.call(w.human, "obj_put", { type: "view", space: "scp", name: "own" })
  const across = w.call(w.human, "obj_put", { type: "view", space: null, name: "across" })
  expect(ids({ view: own.id })).toEqual([a.id])
  expect(ids({ view: own.id, space: "ops" })).toEqual([])
  expect(ids({ view: own.id, spaces: ["scp", "ops"] })).toEqual([a.id])
  expect(ids({ view: across.id })).toEqual([a.id, b.id])
})

test("search finds a word anywhere in a body, past its first 2000 words", () => {
  const { w } = seeded()
  const body = `${Array.from({ length: 2000 }, (_, n) => `w${n}`).join(" ")} quasarneedle`
  const item = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "long", body })
  expect(w.call(w.human, "obj_items", { space: "scp", q: "quasarneedle" }).items.map((i: ObjItemView) => i.id)).toEqual([item.id])
})

test("an external url needs an http(s) scheme and a host", () => {
  const { w } = seeded()
  const put = (url: string) => () => w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "u", external: { web: { id: url, url } } })
  for (const url of [
    "https://",
    "http:///x",
    "https://host:99999/",
    "https://ho st/",
    "https://[zz]/",
    "https://[dead]/",
    "https://[1.2.3.4]/",
    "ftp://host/",
    "https://@/",
  ])
    expect(err(put(url)), url).toBe("invalid_params")
  for (const url of ["https://tracker.test", "http://tracker.test:8080/a?b#c", "https://[::1]:443/x", "https://bücher.test/"])
    expect(put(url)().external.web.url).toBe(url)
})

test("a comparison with several values is any of them", () => {
  expect(parseObjQuery("project:~SCP-1,SCP-2").filter).toEqual({
    or: [
      { field: "project", op: "under", value: "SCP-1" },
      { field: "project", op: "under", value: "SCP-2" },
    ],
  })
  expect(parseObjQuery("-priority:<1,2").filter).toEqual({
    not: {
      or: [
        { field: "priority", op: "lt", value: 1 },
        { field: "priority", op: "lt", value: 2 },
      ],
    },
  })
  const { w } = seeded()
  const p1 = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p1" })
  const i1 = w.call(w.human, "obj_create", { parent: p1.id, kind: "issue", title: "i1" })
  const p2 = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p2" })
  const i2 = w.call(w.human, "obj_create", { parent: p2.id, kind: "issue", title: "i2" })
  w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p3" })
  const got = w.call(w.human, "obj_items", { space: "scp", filter: `project:~${p1.short_id},${p2.short_id}`, sort: [{ field: "number", dir: "asc" }] })
  expect(got.items.map((i: ObjItemView) => i.id)).toEqual([p1.id, i1.id, p2.id, i2.id])
})

test("external on records: put with the record or alone, by whoever may put it, never on views", () => {
  const { w } = seeded()
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "i" })
  const c = w.call(w.human, "obj_put", { type: "comment", item: i.id, body: "hi", external: { tracker: { id: "c-1" } } })
  expect(c.external).toEqual({ tracker: { id: "c-1" } })
  const l = w.call(w.human, "obj_put", { type: "link", item: i.id, url: "https://x.test/1" })
  expect(l.external).toEqual({})
  const l2 = w.call(w.human, "obj_put", { type: "link", id: l.id, external: { tracker: { id: "att-1", synced_version: "1" } } })
  expect(l2).toMatchObject({ id: l.id, url: "https://x.test/1", external: { tracker: { id: "att-1", synced_version: "1" } } })
  const st = w.call(w.human, "obj_put", { type: "state", space: "scp", id: "todo", external: { tracker: { id: "state-todo" } } })
  expect(st).toMatchObject({ id: "todo", name: "Todo", external: { tracker: { id: "state-todo" } } })
  const lbl = w.call(w.human, "obj_put", { type: "label", space: "scp", name: "bug", external: { tracker: { id: "lbl-1" } } })
  expect(err(() => w.call(w.human, "obj_put", { type: "label", space: "scp", name: "feat", external: { tracker: { id: "lbl-1" } } }))).toBe("invalid_params")
  const x = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", external: { tracker: { id: "lbl-1" } } })
  expect(x.external.tracker.id).toBe("lbl-1")
  expect(err(() => w.call(w.human, "obj_put", { type: "comment", id: c.id, external: { key: { id: "k" } } }))).toBe("invalid_params")
  expect(err(() => w.call(w.human, "obj_put", { type: "view", space: "scp", name: "v", external: { tracker: { id: "v" } } }))).toBe("invalid_params")
  const other = w.agent("ep_other")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_other", role: "member" })
  expect(err(() => w.call(other, "obj_put", { type: "comment", id: c.id, external: { tracker: null } }))).toBe("scope_refused")
  expect(err(() => w.call(other, "obj_put", { type: "label", id: lbl.id, external: { tracker: null } }))).toBe("scope_refused")
  expect(w.call(w.human, "obj_records", { type: "comment", item: i.id }).records[0].external).toEqual({ tracker: { id: "c-1" } })
  expect(w.call(w.human, "obj_records", { type: "state", space: "scp" }).records.find((s: { id: string }) => s.id === "todo").external).toEqual({
    tracker: { id: "state-todo" },
  })
  expect(w.call(w.human, "obj_get", { item: i.id, include: ["links"] }).links.records[0].external.tracker.id).toBe("att-1")
  const ev = w.call(w.human, "obj_events", { space: "scp" }).events.filter((e: { type: string }) => e.type === "external")
  expect(ev.map((e: { record: unknown; item: unknown }) => [e.record, e.item])).toEqual([
    [{ type: "comment", id: c.id }, i.id],
    [{ type: "link", id: l.id }, i.id],
    [{ type: "state", id: "todo" }, null],
    [{ type: "label", id: lbl.id }, null],
    [null, x.id],
  ])
})

test("space settings name mirrors: known fields only", () => {
  const { w } = seeded()
  const set = (mirrors: unknown) => w.call(w.human, "obj_space_update", { space: "scp", set: { settings: { mirrors } } })
  expect(w.call(w.human, "obj_spaces", { space: "scp" }).spaces[0].settings.mirrors).toEqual({})
  const ok = {
    tracker: { enabled: true, direction: "both", owns: { title: "external", state: "scp", comment: "external" } },
    gh: { enabled: false, direction: "in" },
  }
  expect(set(ok).settings.mirrors).toEqual(ok)
  expect(Object.keys(set(ok).settings.mirrors)).toEqual(["gh", "tracker"])
  expect(Object.keys(set(ok).settings.mirrors.tracker.owns)).toEqual(["comment", "state", "title"])
  for (const bad of [
    { tracker: { enabled: true } },
    { tracker: { enabled: "yes", direction: "in" } },
    { tracker: { enabled: true, direction: "sideways" } },
    { tracker: { enabled: true, direction: "in", extra: 1 } },
    { tracker: { enabled: true, direction: "in", owns: { nonsense: "scp" } } },
    { tracker: { enabled: true, direction: "in", owns: { title: "both" } } },
    { key: { enabled: true, direction: "in" } },
    { "Not Valid": { enabled: true, direction: "in" } },
    [],
  ])
    expect(err(() => set(bad))).toBe("invalid_params")
})

test("a chat seed as of an event shows the item's external entries then, never a record's", () => {
  const { w, item } = lane()
  w.call(w.human, "obj_update", { item: item.id, set: { ext_key: "imp:1", external: { tracker: { id: "A-1" } } } })
  const at = w.call(w.human, "obj_events", { space: "scp", item: item.id }).events.at(-1).seq
  const c = w.call(w.human, "obj_put", { type: "comment", item: item.id, body: "x" })
  w.call(w.human, "obj_put", { type: "comment", id: c.id, external: { tracker: { id: "C-1" } } })
  w.call(w.human, "obj_update", { item: item.id, set: { ext_key: null, external: { tracker: { id: "A-2" }, desk: { id: "D-1" } } } })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  w.call({ principal: "ep_bob", kind: "human", steward: false }, "obj_chat_start", { item: item.id, at })
  expect(JSON.parse(w.chatsStarted.at(-1)!.seed).context.item.external).toEqual({ key: { id: "imp:1" }, tracker: { id: "A-1" } })
})

test("external entries: ids are unique per kind, a status update's entries are its author's, a removed state frees its ids, ext_key counts", () => {
  const { w } = seeded()
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "i", external: { tracker: { id: "100" } } })
  expect(w.call(w.human, "obj_put", { type: "comment", item: i.id, body: "c", external: { tracker: { id: "100" } } }).external).toEqual({
    tracker: { id: "100" },
  })
  const p = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p" })
  const up = w.call(w.human, "obj_put", { type: "update", item: p.id, health: "on_track", body: "fine" })
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_bob", role: "member" })
  const bob = { principal: "ep_bob", kind: "human" as const, steward: false }
  expect(err(() => w.call(bob, "obj_put", { type: "update", id: up.id, external: { tracker: { id: "u" } } }))).toBe("scope_refused")
  const st = w.call(w.human, "obj_put", { type: "state", space: "scp", name: "QA", category: "started", external: { tracker: { id: "st-1" } } })
  w.call(w.human, "obj_rm", { type: "state", space: "scp", id: st.id })
  expect(w.call(w.human, "obj_put", { type: "state", space: "scp", name: "QA2", category: "started", external: { tracker: { id: "st-1" } } }).external).toEqual(
    { tracker: { id: "st-1" } },
  )
  const full = w.call(w.human, "obj_create", {
    space: "scp",
    kind: "issue",
    title: "full",
    external: Object.fromEntries(Array.from({ length: 16 }, (_, n) => [`s${n}`, { id: "1" }])),
  })
  expect(err(() => w.call(w.human, "obj_update", { item: full.id, set: { ext_key: "k" } }))).toBe("invalid_params")
  const ids = (filter: unknown) =>
    w.call(w.human, "obj_items", { space: "scp", filter, sort: [{ field: "number", dir: "asc" }] }).items.map((x: ObjItemView) => x.id)
  expect(ids({ field: "external", op: "null" })).toEqual([p.id])
  expect(ids({ field: "external", op: "neq", value: "tracker:100" })).toEqual([p.id, full.id])
  expect(ids({ field: "external", op: "nin", value: ["tracker:100", "s3:1"] })).toEqual([p.id])
  const evs = w.call(w.human, "obj_events", { space: "scp", item: i.id }).events
  w.call(w.human, "obj_update", { item: i.id, set: { external: { zeta: { id: "z" }, alpha: { id: "a" } } } })
  const last = w.call(w.human, "obj_events", { space: "scp", item: i.id }).events.at(-1)
  expect(evs.length).toBeGreaterThan(0)
  expect(Object.keys(last.changes.external.to)).toEqual(["alpha", "zeta"])
})

test("a template carries no external entries, in its fields or its children", () => {
  const { w } = seeded()
  const put = (extra: Record<string, unknown>) => () =>
    w.call(w.human, "obj_put", { type: "template", space: "scp", kind: "issue", name: "t", fields: { title: "x" }, ...extra })
  expect(err(put({ fields: { title: "x", external: { tracker: { id: "1" } } } }))).toBe("invalid_params")
  expect(err(put({ children: [{ kind: "issue", title: "c", external: { tracker: { id: "2" } } }] }))).toBe("invalid_params")
  expect(err(put({ fields: { title: "x", ext_key: "shared-1" } }))).toBe("invalid_params")
  expect(err(put({ children: [{ kind: "issue", title: "c", ext_key: "shared-2" }] }))).toBe("invalid_params")
  const ok = put({})() as { id: string }
  expect(err(() => w.call(w.human, "obj_put", { type: "template", id: ok.id, fields: { external: { tracker: { id: "1" } } } }))).toBe("invalid_params")
})

test("a side chat's reply waits behind an event callback the host refused, then follows it", () => {
  const { w, item } = lane()
  const chat = w.call(w.human, "obj_chat_start", { item: item.id })
  const handle: string = chat.endpoint
  w.endpoints.set(`ep_${handle}`, ep())
  w.agent(`ep_${handle}`)
  const launcher = { principal: `ep_${handle}`, kind: "agent" as const, steward: false }
  w.call(launcher, "obj_chat_state", { chat: chat.id, state: "ready", token: w.chatsStarted[0]!.token })
  const before = w.emittedSeqs.length
  w.failEmits.left = 2
  w.call(w.human, "obj_update", { item: item.id, set: { priority: 1 } })
  w.call(launcher, "obj_chat_reply", { chat: chat.id, text: "because" })
  expect(w.chatMessages).toEqual([])
  expect(w.emittedSeqs.length).toBe(before)
  w.obj.flush()
  expect(w.emittedSeqs.length).toBeGreaterThan(before)
  expect(w.chatMessages.map((m) => m.message)).toMatchObject([{ from: "chat", text: "because" }])
})

test("a change with more callbacks than one call takes arguments is queued whole and published", () => {
  const { w } = seeded()
  const n = 1_200_000
  const before = w.emittedSeqs.length
  const events = Array.from({ length: n }, (_, i) => ({ space: "s", seq: i + 1, event: {}, item: null }))
  // biome-ignore lint/suspicious/noExplicitAny: drives the engine's commit publication directly
  ;(w.obj as any).emit({ caller: w.human, events, deliveries: [] })
  expect(w.emittedSeqs.length - before).toBe(n)
  expect(w.emittedSeqs.at(-1)).toBe(n)
})

test("a priority name is one of the five, never a property every object has", () => {
  const { w } = seeded()
  for (const name of ["constructor", "toString", "__proto__", "hasOwnProperty"]) {
    expect(err(() => w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", priority: name }))).toBe("invalid_params")
    expect(err(() => w.call(w.human, "obj_items", { space: "scp", filter: { field: "priority", op: "lte", value: name } }))).toBe("invalid_params")
  }
  expect(w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", priority: "high" }).priority).toBe(2)
})

test("a relative filter date is measured from the host's clock, not the machine's", () => {
  const { w } = seeded()
  w.clock.now = Date.parse("2026-01-01T12:00:00Z")
  const item = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "x", due: "2026-01-02" })
  const ids = (value: string) =>
    w.call(w.human, "obj_items", { space: "scp", filter: { field: "due", op: "eq", value } }).items.map((i: { id: string }) => i.id)
  expect(ids("+1d")).toEqual([item.id])
  expect(ids("today")).toEqual([])
})

test("obj_records removed: true adds an item's removed links, each with removed_at and its entries", () => {
  const { w } = seeded()
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "i" })
  const link = (n: number, external?: Record<string, unknown>) => {
    w.clock.now += 1
    return w.call(w.human, "obj_put", { type: "link", item: i.id, url: `https://x.test/${n}`, ...(external ? { external } : {}) })
  }
  const first = link(1)
  const gone = link(2, { tracker: { id: "att-2" } })
  const last = link(3)
  w.clock.now += 1000
  const removedAt = new Date(w.clock.now).toISOString()
  w.call(w.human, "obj_rm", { type: "link", id: gone.id })

  const plain = w.call(w.human, "obj_records", { type: "link", item: i.id })
  expect(plain.records).toEqual([first, last])
  expect(Object.keys(plain)).toEqual(["records", "cursor", "principals"])

  const all = w.call(w.human, "obj_records", { type: "link", item: i.id, removed: true })
  expect(all.records).toEqual([first, { ...gone, removed_at: removedAt }, last])
  expect(all.removed).toBe(true)
  expect("removed_at" in all.records[0]).toBe(false)

  const ids: string[] = []
  let cursor: string | null = null
  do {
    const page = w.call(w.human, "obj_records", { type: "link", item: i.id, removed: true, limit: 1, ...(cursor ? { cursor } : {}) })
    expect(page.records).toHaveLength(1)
    ids.push(page.records[0].id)
    cursor = page.cursor
  } while (cursor)
  expect(ids).toEqual([first.id, gone.id, last.id])

  w.call(w.human, "obj_put", { type: "link", id: gone.id, external: { tracker: { id: "att-9", synced_version: "7" } } })
  const after = w.call(w.human, "obj_records", { type: "link", item: i.id, removed: true }).records[1]
  expect(after).toMatchObject({ id: gone.id, removed_at: removedAt, external: { tracker: { id: "att-9", synced_version: "7" } } })
  expect(w.call(w.human, "obj_records", { type: "link", item: i.id }).records).toEqual([first, last])

  w.call(w.human, "obj_put", { type: "link", item: i.id, url: "https://x.test/2" })
  const restored = w.call(w.human, "obj_records", { type: "link", item: i.id, removed: true }).records[1]
  expect(restored.id).toBe(gone.id)
  expect("removed_at" in restored).toBe(false)
})

test("obj_records removed: true lists a removed relation from either end, and hides one whose other end the caller cannot see", () => {
  const { w } = seeded()
  w.call(w.human, "obj_space_create", { slug: "priv", key: "PRV" })
  const member = w.agent("ep_a")
  w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_a", role: "member" })
  const a = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "a" })
  const b = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "b" })
  const c = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "c" })
  const hidden = w.call(w.human, "obj_create", { space: "priv", kind: "issue", title: "h" })
  const blocks = w.call(w.human, "obj_put", { type: "relation", item: a.id, relation: "blocks", to: b.id, external: { tracker: { id: "rel-1" } } })
  w.clock.now += 1
  const related = w.call(w.human, "obj_put", { type: "relation", item: a.id, relation: "related", to: c.id })
  w.clock.now += 1
  const secret = w.call(w.human, "obj_put", { type: "relation", item: a.id, relation: "related", to: hidden.id })
  w.clock.now += 1000
  const removedAt = new Date(w.clock.now).toISOString()
  w.call(w.human, "obj_rm", { type: "relation", id: blocks.id })
  w.call(w.human, "obj_rm", { type: "relation", id: secret.id })

  expect(w.call(w.human, "obj_records", { type: "relation", item: a.id }).records).toEqual([related])
  expect(w.call(w.human, "obj_records", { type: "relation", item: b.id }).records).toEqual([])

  const fromA = w.call(w.human, "obj_records", { type: "relation", item: a.id, removed: true })
  expect(fromA.removed).toBe(true)
  expect(fromA.records).toEqual([{ ...blocks, removed_at: removedAt }, related, { ...secret, removed_at: removedAt }])
  const fromB = w.call(w.human, "obj_records", { type: "relation", item: b.id, removed: true })
  expect(fromB.records).toEqual([{ ...blocks, relation: "blocked_by", removed_at: removedAt }])
  expect(fromB.records[0].external).toEqual({ tracker: { id: "rel-1" } })

  expect(w.call(member, "obj_records", { type: "relation", item: a.id, removed: true }).records.map((r: { id: string }) => r.id)).toEqual([
    blocks.id,
    related.id,
  ])

  w.call(w.human, "obj_put", { type: "relation", id: blocks.id, external: { tracker: { id: "rel-2" } } })
  expect(w.call(w.human, "obj_records", { type: "relation", item: b.id, removed: true }).records[0]).toMatchObject({
    id: blocks.id,
    removed_at: removedAt,
    external: { tracker: { id: "rel-2" } },
  })
})

test("obj_records refuses removed for any value but true and any type but link and relation", () => {
  const { w } = seeded()
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "p" })
  for (const removed of [false, null, 1, "true", {}])
    for (const type of ["link", "relation"])
      expect(() => w.call(w.human, "obj_records", { type, item: i.id, removed })).toThrow("removed is true, with type link or relation")
  for (const type of ["comment", "milestone", "update"])
    expect(err(() => w.call(w.human, "obj_records", { type, item: i.id, removed: true }))).toBe("invalid_params")
  for (const type of ["state", "label", "cycle", "view", "template"])
    expect(err(() => w.call(w.human, "obj_records", { type, space: "scp", removed: true }))).toBe("invalid_params")
  expect(err(() => w.call(w.human, "obj_records", { type: "link", item: "SCP-404", removed: false }))).toBe("invalid_params")
})

test("the client's records sends removed only when asked and answers the server's marker", async () => {
  const { w } = seeded()
  const sent: Record<string, unknown>[] = []
  const client = new ObjectivesClient(async (method, params) => {
    sent.push(params)
    return w.call(w.human, method, params)
  })
  const i = w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "i" })
  const link = w.call(w.human, "obj_put", { type: "link", item: i.id, url: "https://x.test/1" })
  w.call(w.human, "obj_rm", { type: "link", id: link.id })
  expect((await client.records("link", { item: i.id })).records).toEqual([])
  expect((await client.records("link", { item: i.id }, { removed: false, limit: 5 })).removed).toBeUndefined()
  const page = await client.records("link", { item: i.id }, { removed: true })
  expect(page.removed).toBe(true)
  expect(page.records.map((r) => r.id)).toEqual([link.id])
  expect(sent).toEqual([
    { type: "link", item: i.id },
    { type: "link", item: i.id, limit: 5 },
    { type: "link", item: i.id, removed: true },
  ])
})

function grantReceipt() {
  const { w } = seeded()
  const lead = w.agent("ep_lead")
  w.agent("ep_worker")
  w.parents.set("ep_worker", lead.principal)
  w.call(w.human, "obj_space_member", { space: "scp", principal: lead.principal, role: "member", tree: true })
  const parent = w.call(w.human, "obj_create", { space: "scp", kind: "project", agent: lead.principal, title: "work" })
  const input = {
    from: lead.principal,
    from_holder: "lead",
    child: "ep_worker",
    child_holder: "worker",
    objective: { kind: "issue" as const, brief: "hello" },
    title: "test",
    granter_item: parent.id as string,
  }
  const op = (at = w.clock.now) => `g_${at}_${"a".repeat(32)}`
  const effects = () => ({ events: w.emitted, deliveries: w.delivered.length })
  const map = (id: string, args = input) => w.obj.mapGrantReceipt("bridge:test", id, lead, args)
  const sql = (w.obj as unknown as { sql: Sql }).sql
  return { w, input, parent, op, map, sql, effects }
}

test("a grant receipt replays only its original inputs and only to current readers", () => {
  const { w, input, op, map, effects } = grantReceipt()
  const first = map(op())
  expect(first).toMatchObject({ endpoint: input.child, mapping: { short_id: "SCP-2" } })
  let before = effects()
  expect(map(op(), { ...input, objective: { brief: "hello", kind: "issue" } })).toEqual(first)
  for (const key of ["from", "from_holder", "child", "child_holder", "title", "granter_item"])
    expect(err(() => map(op(), { ...input, [key]: "other" }))).toBe("invalid_params")
  expect(err(() => map(op(), { ...input, objective: { ...input.objective, brief: "other" } }))).toBe("invalid_params")
  expect(effects()).toEqual(before)
  w.call(w.human, "obj_space_member", { space: "scp", principal: input.from, role: "member", tree: false })
  before = effects()
  expect(map(op())).toEqual({ mapping: null })
  expect(effects()).toEqual(before)
})

test("grant receipts expire at 24 hours even after collection and allow five minutes of clock skew", () => {
  const { w, op, map, sql, effects } = grantReceipt()
  const id = op()
  let before = effects()
  for (const bad of [op(w.clock.now + 300_001), op(-1), id.replace("g_", "g_0"), id.toUpperCase(), id.slice(1), id.slice(0, -1), op(1e20)])
    expect(err(() => map(bad))).toBe("invalid_params")
  expect(effects()).toEqual(before)
  expect(map(op(w.clock.now + 300_000)).mapping).toBeTruthy()
  const answer = map(id)
  before = effects()
  w.clock.now += 86_399_999
  expect(map(id)).toEqual(answer)
  w.clock.now++
  expect(map(id)).toEqual({ mapping: null })
  expect(sql.all("SELECT op_id FROM obj_grant_receipts WHERE op_id = ?", id)).toEqual([])
  expect(map(id)).toEqual({ mapping: null })
  expect(effects()).toEqual(before)
})

test("a failed receipt write rolls back the child and events, a refused mapping commits a stable null", () => {
  const { w, op, map, sql, parent, input, effects } = grantReceipt()
  let before = effects()
  sql.all("CREATE TRIGGER fail_receipt BEFORE UPDATE ON obj_grant_receipts BEGIN SELECT RAISE(ABORT, 'disk full'); END")
  expect(() => map(op())).toThrow()
  expect(effects()).toEqual(before)
  expect(sql.all("SELECT * FROM obj_grant_receipts")).toHaveLength(0)
  expect(sql.all("SELECT * FROM obj_items")).toHaveLength(1)
  sql.all("DROP TRIGGER fail_receipt")
  w.call(w.human, "obj_update", { item: parent.id, set: { agent: null } })
  before = effects()
  expect(map(op())).toEqual({ mapping: null })
  expect(effects()).toEqual(before)
  w.call(w.human, "obj_update", { item: parent.id, set: { agent: input.from } })
  before = effects()
  expect(map(op())).toEqual({ mapping: null })
  expect(effects()).toEqual(before)
  expect(map(op(w.clock.now + 1)).mapping?.short_id).toBe("SCP-2")
})

const providerHome = `h_${"1".repeat(32)}`
const system: ObjCaller = { principal: "system", kind: "human", steward: true }
type Plan = { op_id: string; expires_at: string; state: string; result: { ask: { id: string }; seq: number } }
function binding(w: World) {
  const call = (caller: ObjCaller, method: string, params: Record<string, unknown>) =>
    w.obj.providerCall(providerHome, caller, method, { home: providerHome, ...params })
  const send = (method: string, params: Record<string, unknown>) => call(w.human, "provider_send", { method, params }) as Plan
  const finish = (op: string, params: Record<string, unknown>) =>
    call(system, "provider_idem_store", { expected_op: op, caller: "ep_human", key: "k", ...params })
  const rows = () => w.sql.all("SELECT * FROM obj_idem")
  return { call, send, finish, rows }
}

test("provider send and finish isolate marked, unmarked and expired generations", () => {
  const { w, item } = lane()
  const { send, finish, rows, call } = binding(w)
  const params = { item: item.id, text: "ready?", client_id: "k" }
  const plan = send("obj_ask", params)
  expect(plan.op_id).toMatch(/^s_[0-9a-f]{32}$/)
  expect(plan.state).toBe("planned")
  const final = { ask: plan.result.ask, answer: null, pending: true, message: "msg_1" }
  const before = rows()
  expect(w.call(w.human, "obj_ask", params)).toMatchObject({ duplicate: true, ask: plan.result.ask })
  expect(w.call(w.human, "obj_ask", params)).not.toHaveProperty("op_id")
  for (const result of [null, final]) {
    expect(w.call(system, "obj_idem_store", { caller: "ep_human", key: "k", result })).toEqual({ ok: true })
    expect(rows()).toEqual(before)
    for (const mismatch of [{ caller: "ep_bob" }, { key: "other" }, { expected_op: `s_${"f".repeat(32)}` }]) {
      expect(finish(plan.op_id, { result, ...mismatch })).toEqual({ status: "stale" })
      expect(rows()).toEqual(before)
    }
  }
  for (const wrong of [
    {},
    { result: null },
    { result: {} },
    { result: final, expected_op: "bad" },
    { result: { ...final, ask: { id: "cmt_other" } } },
    { result: { ...final, duplicate: true } },
    { result: { ...final, send: {} } },
  ])
    expect(err(() => finish(plan.op_id, wrong))).toBe("invalid_params")
  expect(err(() => call(w.human, "provider_idem_store", {}))).toBe("unauthorized")
  expect(err(() => call(system, "provider_grant_map", { home: "other" }))).toBe("unauthorized")
  for (const bad of [
    { method: "obj_create", params },
    { method: "obj_ask", params: {} },
    { method: "obj_ask", params: { ...params, home: "org" } },
    { method: "obj_ask", params: { ...params, wait_s: 2 } },
  ])
    expect(err(() => call(w.human, "provider_send", bad))).toBe("invalid_params")
  expect(err(() => call({ ...w.human, readOnly: true }, "provider_send", { method: "obj_ask", params }))).toBe("unauthorized")
  expect(err(() => w.call(system, "provider_send", {}))).toBe("method_not_found")
  expect(rows()).toEqual(before)
  w.clock.now += 86_399_999
  expect(send("obj_ask", params)).toMatchObject({ op_id: plan.op_id, expires_at: plan.expires_at, result: { duplicate: true } })
  expect(finish(plan.op_id, { result: final })).toEqual({ status: "stored" })
  w.sql.all("CREATE TRIGGER no_repeat BEFORE UPDATE ON obj_idem BEGIN SELECT RAISE(ABORT, 'second write'); END")
  expect(finish(plan.op_id, { result: Object.fromEntries(Object.entries(final).reverse()) })).toEqual({ status: "stored" })
  expect(err(() => finish(plan.op_id, { result: { ...final, message: "msg_2" } }))).toBe("invalid_params")
  expect(err(() => finish(plan.op_id, { result: null }))).toBe("invalid_params")
  expect(send("obj_ask", params)).toMatchObject({ state: "stored", expires_at: plan.expires_at, result: final })
  const stored = rows()
  w.clock.now++
  expect(finish(plan.op_id, { result: final })).toEqual({ status: "stale" })
  expect(rows()).toEqual(stored)
  w.sql.all("DROP TRIGGER no_repeat")
  w.call(w.human, "obj_ask", params)
  expect(send("obj_ask", params)).toMatchObject({ state: "legacy", op_id: null, result: { duplicate: true } })
  const legacy = rows()
  expect(finish(plan.op_id, { result: final })).toEqual({ status: "stale" })
  expect(rows()).toEqual(legacy)
  w.obj.idemStore("ep_human", "k", null)
  expect(rows()).toEqual([])
  const next = send("obj_ask", params)
  expect(next.op_id).not.toBe(plan.op_id)
  w.clock.now += 86_400_000
  w.call(w.human, "obj_create", { space: "scp", kind: "issue", title: "other", client_id: "k" })
  expect(rows()).toMatchObject([{ op_id: null, send_state: null }])
})

test("a conditional forget deletes only a turn plan and a failed finish rolls back", () => {
  const { w, item } = lane()
  const { send, finish, rows } = binding(w)
  const chat = w.call(w.human, "obj_chat_start", { item: item.id })
  const launcher = w.agent(`ep_${chat.endpoint}`)
  w.endpoints.set(launcher.principal, ep())
  w.call(launcher, "obj_chat_state", { chat: chat.id, state: "ready", token: w.chatsStarted[0]!.token })
  const params = { chat: chat.id, text: "turn", client_id: "k" }
  const a = send("obj_chat_send", params)
  const before = rows()
  expect(err(() => finish(a.op_id, { result: { id: "msg_1", seq: 2 } }))).toBe("invalid_params")
  w.sql.all("CREATE TRIGGER fail_finish BEFORE UPDATE ON obj_idem BEGIN SELECT RAISE(ABORT, 'disk full'); END")
  expect(() => finish(a.op_id, { result: { id: "msg_1", seq: 1 } })).toThrow("disk full")
  expect(rows()).toEqual(before)
  w.obj.chatUnsend(chat.id, 1)
  expect(finish(a.op_id, { result: null })).toEqual({ status: "forgotten" })
  expect(finish(a.op_id, { result: null })).toEqual({ status: "stale" })
  expect(send("obj_chat_send", params).op_id).not.toBe(a.op_id)
  const replacement = rows()
  expect(finish(a.op_id, { result: null })).toEqual({ status: "stale" })
  expect(rows()).toEqual(replacement)
})

test("two provider connections serialize a spend and a finish racing a replacement", () => {
  const dir = mkdtempSync(join(tmpdir(), "provider-ops-"))
  const db = new Database(join(dir, "obj.db"))
  const other = new Database(join(dir, "obj.db"))
  try {
    db.exec("PRAGMA journal_mode=WAL")
    other.exec("PRAGMA busy_timeout=0")
    const w = world(undefined, db)
    const second = world(undefined, other)
    for (const world of [w, second]) world.agent("ep_worker")
    w.call(w.human, "obj_space_create", { slug: "scp", key: "SCP" })
    w.call(w.human, "obj_space_member", { space: "scp", principal: "ep_worker", role: "member" })
    const parent = w.call(w.human, "obj_create", { space: "scp", kind: "project", title: "work" })
    const spend = {
      op_id: `g_${w.clock.now}_${"b".repeat(32)}`,
      granter: "ep_human",
      endpoint: "ep_worker",
      title: "test",
      objective: { kind: "issue", item: parent.id },
    }
    const map = (world: World, extra = {}) => binding(world).call(system, "provider_grant_map", { ...spend, ...extra })
    const answer = db.transaction(() => {
      const first = map(w)
      expect(() => map(second)).toThrow(/locked|busy/)
      return first
    })()
    expect(answer).toMatchObject({ mapping: { short_id: "SCP-2" } })
    expect(map(second)).toEqual(answer)
    expect(err(() => map(second, { title: "other" }))).toBe("invalid_params")
    expect(second.emitted).toBe(0)
    expect(second.delivered).toHaveLength(0)
    expect(w.sql.all("SELECT * FROM obj_grant_receipts")).toHaveLength(1)
    expect(w.sql.all("SELECT * FROM obj_items")).toHaveLength(2)
    const { send, rows } = binding(w)
    const { finish } = binding(second)
    const params = { item: "SCP-2", text: "ready?", client_id: "k" }
    const a = send("obj_ask", params)
    const result = { ask: a.result.ask, message: "msg_a", pending: true, answer: null }
    w.clock.now += 86_400_000
    db.transaction(() => {
      expect(send("obj_ask", params).op_id).not.toBe(a.op_id)
      expect(() => finish(a.op_id, { result })).toThrow(/locked|busy/)
    })()
    const before = rows()
    expect(finish(a.op_id, { result })).toEqual({ status: "stale" })
    expect(rows()).toEqual(before)
    expect(map(w)).toEqual({ mapping: null })
    expect(map(w)).toEqual({ mapping: null })
    expect(w.sql.all("SELECT * FROM obj_grant_receipts")).toHaveLength(0)
    expect(w.sql.all("SELECT * FROM obj_items")).toHaveLength(2)
  } finally {
    db.close()
    other.close()
    rmSync(dir, { recursive: true, force: true })
  }
})

function providerGrant() {
  const { w, input, op, parent, effects, sql } = grantReceipt()
  const { call } = binding(w)
  const map = (op_id = op()) =>
    call(system, "provider_grant_map", {
      op_id,
      granter: input.from,
      endpoint: input.child,
      objective: input.objective,
      title: input.title,
      granter_item: input.granter_item,
    })
  return { w, input, op, parent, effects, sql, map }
}

test("provider grant mapping refuses a review-marked store without review support before writing", () => {
  const { w, map, effects, sql } = providerGrant()
  expect(w.obj.reviewsEnabled).toBe(false)
  sql.all("INSERT INTO obj_review_policy (space, generation) VALUES ('', 1)")
  const snapshot = () => ({ writes: sql.all("SELECT total_changes() AS writes"), ...effects() })
  const before = snapshot()
  expect(err(map)).toBe("unavailable")
  expect(snapshot()).toEqual(before)
  expect(sql.all("SELECT * FROM obj_grant_receipts")).toEqual([])
  expect(sql.all("SELECT * FROM obj_items")).toHaveLength(1)
})

test("provider grant denial, rollback and replay retain one receipt per home and spend", () => {
  const { w, input, map, op, parent, effects, sql } = providerGrant()
  const before = effects()
  sql.all("CREATE TRIGGER fail_provider_receipt BEFORE UPDATE ON obj_grant_receipts BEGIN SELECT RAISE(ABORT,'disk full'); END")
  expect(() => map()).toThrow("disk full")
  expect(sql.all("SELECT * FROM obj_grant_receipts")).toHaveLength(0)
  expect(sql.all("SELECT * FROM obj_items")).toHaveLength(1)
  expect(effects()).toEqual(before)
  sql.all("DROP TRIGGER fail_provider_receipt")
  w.call(w.human, "obj_update", { item: parent.id, set: { agent: null } })
  expect(map()).toEqual({ mapping: null })
  w.call(w.human, "obj_update", { item: parent.id, set: { agent: input.from } })
  const restored = effects()
  expect(map()).toEqual({ mapping: null })
  expect(effects()).toEqual(restored)
  expect(sql.all("SELECT * FROM obj_grant_receipts")).toHaveLength(1)
  expect(map(op(w.clock.now + 1))).toMatchObject({ mapping: { short_id: "SCP-2" } })
  expect(sql.all("SELECT * FROM obj_grant_receipts")).toHaveLength(2)
})

for (const action of ["store", "forget"])
  for (const change of ["op_id", "send_state"])
    test(`provider ${action} checks ${change} on the write after reading the plan`, () => {
      const { w, item } = lane()
      const { send, finish } = binding(w)
      const chat = w.call(w.human, "obj_chat_start", { item: item.id })
      const launcher = w.agent(`ep_${chat.endpoint}`)
      w.endpoints.set(launcher.principal, ep())
      w.call(launcher, "obj_chat_state", { chat: chat.id, state: "ready", token: w.chatsStarted[0]!.token })
      const plan = send("obj_chat_send", { chat: chat.id, text: "turn", client_id: "k" })
      const result = action === "store" ? { seq: 1, id: "msg_1" } : null
      const all = w.sql.all.bind(w.sql)
      let matched: number | undefined
      w.sql.all = <T>(query: string, ...params: SqlValue[]) => {
        if (!/^(UPDATE|DELETE FROM) obj_idem /.test(query)) return all<T>(query, ...params)
        if (change === "op_id") all("UPDATE obj_idem SET op_id = ?", `s_${"2".repeat(32)}`)
        else all("UPDATE obj_idem SET send_state = 'stored', result = ?", JSON.stringify({ seq: 1, id: "msg_other" }))
        const written = all<T>(query, ...params)
        matched = written.length
        return written
      }
      if (change === "op_id") expect(finish(plan.op_id, { result })).toEqual({ status: "stale" })
      else expect(err(() => finish(plan.op_id, { result }))).toBe("invalid_params")
      expect(matched).toBe(0)
    })
