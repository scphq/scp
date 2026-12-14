import { Database } from "bun:sqlite"
import { describe, expect, test } from "bun:test"
import { RelayCore } from "./core"
import { LIMITS, type ScopeActor } from "./protocol"
import type { Sql, SqlValue } from "./sql"

const START = "Thu-Oct-15-10:00:00-2026"
const key = (pid: number, start = START) => `pid:${pid}:${start}`
const REBOOTED = "Sat-Oct-17-08:00:00-2026"
const HUMAN: ScopeActor = { kind: "human", tty: true }
const self = (id: string): ScopeActor => ({ kind: "endpoint", id, auth: "session" })
const S = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b"
const S2 = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5c"
const DAEMON = 3
const CWD = "/work/app"

/** a parent `lead` in a terminal session, and a harness daemon (pid 3) that runs background sessions as its own children */
function setup() {
  const clock = { now: 1_800_000_000_000 }
  const dead = new Set<number>()
  const reused = new Set<number>()
  const db = new Database(":memory:")
  const sql: Sql = { all: <T>(query: string, ...params: SqlValue[]) => db.query(query).all(...params) as T[] }
  const core = new RelayCore(sql, {
    now: () => clock.now,
    hash: (value: string) => new Bun.CryptoHasher("sha256").update(value).digest("hex"),
    transaction: <T>(fn: () => T): T => db.transaction(fn)(),
    alive: (pid) => !dead.has(pid),
    startOf: (pid, expected) => (reused.has(pid) ? "Fri-Oct-16-10:00:00-2026" : expected),
  })
  core.migrate()
  const lead = core.claim({ handle: "lead", harness: "claude-code", process: key(5), session: key(5), lineage: [key(5), key(1)] }).endpoint
  const bg = (pid: number, extra: Record<string, unknown> = {}) => ({
    harness: "claude-code",
    cwd: CWD,
    process: key(pid),
    session: key(pid),
    lineage: [key(pid), key(DAEMON)],
    ...extra,
  })
  /** a hook of the daemon's session `pid`: it has the daemon's environment, so no name and no grant */
  const hook = (pid: number, extra: Record<string, unknown> = {}) => core.claim(bg(pid, { handle: "claude-app", ...extra }), { transient: true })
  /** the scp shim of session `pid`, with the name and grant the launcher put in its mount */
  const shim = (pid: number, extra: Record<string, unknown> = {}) => core.claim(bg(pid, { handle: "claude-app", ...extra }))
  const tool = (id: string, pid: number, session: string) =>
    core.event(id, { kind: "tool", tool: "Bash", session_id: session }, { transient: true, process: key(pid) })
  const peer = core.claim({ handle: "peer", harness: "codex" }).endpoint
  core.rulesSet(HUMAN, { endpoint: "peer", out: ["*"] })
  return { core, clock, dead, reused, lead, hook, shim, tool, peer, sql }
}

const local = (core: RelayCore) =>
  core
    .list({ all: true })
    .filter((view) => view.kind === "agent" && view.presence !== "offline" && view.address.startsWith("local/") && view.address !== "local/peer")
    .map((view) => view.address)
    .sort()

/** `w1` launched in the background by `lead` with a grant, run in the daemon's session pid 10 of harness session S */
function launched(order: "hook" | "shim" = "hook") {
  const ctx = setup()
  const { core, lead, hook, shim, tool } = ctx
  const grant = core.grant(self(lead.id), { name: "w1" }).token
  const named = { handle: "w1", grant }
  if (order === "hook") hook(10, { harness_session: S })
  const w1 = shim(10, { ...named, harness_session: S }).endpoint
  if (order === "shim") hook(10, { harness_session: S })
  tool(w1.id, 10, S)
  return { ...ctx, grant, named, w1 }
}

describe("a background session the harness daemon runs", () => {
  for (const order of ["hook", "shim"] as const) {
    test(`comes up as its name under its launcher (${order} first)`, () => {
      const { core, lead, w1 } = launched(order)
      expect(w1.address).toBe("local/w1")
      expect(core.whoami(w1.id).parent).toBe(lead.address)
      expect(local(core)).toEqual(["local/lead", "local/w1"])
    })
  }

  test("comes up under its launcher while its hook is still connected", () => {
    const { core, lead, hook, shim, sql } = setup()
    const grant = core.grant(self(lead.id), { name: "w1" }).token
    const first = hook(10, { harness_session: S }).endpoint
    sql.all(`UPDATE endpoints SET connections = 1 WHERE id = ?`, first.id)
    const w1 = shim(10, { handle: "w1", grant, harness_session: S }).endpoint
    expect(w1.address).toBe("local/w1")
    expect(core.whoami(w1.id).parent).toBe(lead.address)
  })

  for (const how of ["the hook", "the shim", "a shim without its name"] as const) {
    test(`resumed in a new daemon process, keeps its name, parent and mail, taken back by ${how}`, () => {
      const { core, lead, hook, shim, peer, named, w1, dead, clock } = launched()
      core.disconnect(w1.id)
      dead.add(10)
      core.send(peer.id, { to: "w1", body: "while away" })
      clock.now += 1000
      expect(core.whoami(w1.id).presence).not.toBe("offline")
      const back =
        how === "the hook"
          ? hook(11, { harness_session: S })
          : how === "the shim"
            ? shim(11, { ...named, harness_session: S })
            : shim(11, { harness_session: S })
      expect(back.endpoint.id).toBe(w1.id)
      const again = how === "the hook" ? shim(11, { ...named, harness_session: S }) : hook(11, { harness_session: S })
      expect(again.endpoint.id).toBe(w1.id)
      expect(core.whoami(w1.id).address).toBe("local/w1")
      expect(core.whoami(w1.id).parent).toBe(lead.address)
      expect(core.inbox(w1.id).map((m) => m.body.text)).toEqual(["while away"])
      expect(local(core)).toEqual(["local/lead", "local/w1"])
    })
  }

  test("resumed after its hook ended and the session went offline, as the daemon respawns it, keeps its name", () => {
    const { core, lead, hook, shim, named, w1, dead, clock } = launched()
    core.disconnect(w1.id)
    core.event(w1.id, { kind: "session_end" }, { transient: true, process: key(10) })
    dead.add(10)
    clock.now += (LIMITS.restartGraceS + 1) * 1000
    expect(hook(12, { harness_session: S }).endpoint.id).toBe(w1.id)
    expect(shim(12, { ...named, harness_session: S }).endpoint.id).toBe(w1.id)
    expect(core.whoami(w1.id).parent).toBe(lead.address)
    expect(local(core)).toEqual(["local/lead", "local/w1"])
  })

  test("forked on resume, a new harness session: the shim's name takes the endpoint back from the hook's", () => {
    const { core, lead, hook, shim, named, w1, dead, clock } = launched()
    core.disconnect(w1.id)
    dead.add(10)
    clock.now += 1000
    const fresh = hook(13, { harness_session: S2 }).endpoint
    expect(fresh.id).not.toBe(w1.id)
    expect(shim(13, { ...named, harness_session: S2 }).endpoint.id).toBe(w1.id)
    expect(hook(13, { harness_session: S2 }).endpoint.id).toBe(w1.id)
    expect(core.whoami(w1.id).address).toBe("local/w1")
    expect(core.whoami(w1.id).parent).toBe(lead.address)
    expect(local(core)).toEqual(["local/lead", "local/w1"])
  })

  test("after a broker restart and a reboot that recycled its pid, its sessions resume under their names", () => {
    const { core, lead, hook, shim, named, w1, reused, clock } = launched()
    core.disconnect(w1.id)
    core.disconnect(lead.id)
    reused.add(10)
    reused.add(5)
    clock.now += 2000
    const after = { process: key(10, REBOOTED), session: key(10, REBOOTED), lineage: [key(10, REBOOTED), key(DAEMON, REBOOTED)] }
    expect(hook(10, { ...after, harness_session: S }).endpoint.id).toBe(w1.id)
    expect(shim(10, { ...after, ...named, harness_session: S }).endpoint.id).toBe(w1.id)
    expect(core.whoami(w1.id).parent).toBe(lead.address)
    expect(local(core)).toEqual(["local/w1"])
  })

  /** `w1` stopped by the claude-bg policy: hibernated with its revive record, then its process gone, with mail since */
  function stopped() {
    const ctx = launched()
    const { core, peer, w1, dead, clock } = ctx
    const ref = JSON.stringify({ via: "claude-bg", harness: "claude-code", session: S, cwd: CWD, argv: ["claude", "--bg", "--resume", S] })
    core.brokerHibernate(w1.id, { wake: "claude-bg", ref })
    core.disconnect(w1.id)
    dead.add(10)
    core.send(peer.id, { to: "w1", body: "while stopped" })
    clock.now += 1000
    return ctx
  }

  for (const order of ["hook", "shim"] as const) {
    test(`stopped and resumed under a new session id that reports its origin, takes its name back awake (${order} first)`, () => {
      const { core, lead, hook, shim, named, w1 } = stopped()
      const fork = { harness_session: S2, harness_origin: S }
      if (order === "hook") expect(hook(13, { harness_session: S2 }).endpoint.id).not.toBe(w1.id)
      expect(shim(13, { ...named, ...fork }).endpoint.id).toBe(w1.id)
      expect(core.objLocalSource(w1.id)?.session).toBe(S2)
      expect(hook(13, { harness_session: S2 }).endpoint.id).toBe(w1.id)
      expect(core.whoami(w1.id)).toMatchObject({ address: "local/w1", parent: lead.address })
      expect(core.list({ all: true }).find((view) => view.id === w1.id)?.presence).not.toBe("hibernated")
      expect(core.inbox(w1.id).map((m) => m.body.text)).toEqual(["while stopped"])
      expect(local(core)).toEqual(["local/lead", "local/w1"])
    })
  }

  for (const origin of [false, true])
    test(`woken by its waker's ticket under a new session id, its hooks first, leaves no second endpoint of that session (${origin ? "with" : "without"} origin)`, () => {
      const { core, lead, hook, shim, tool, named, w1 } = stopped()
      const ticket = core.wakeDue(w1.id)?.ticket
      expect(ticket).toMatch(/^kwt_/)
      const fresh = hook(13, { harness_session: S2 }).endpoint
      expect(fresh.id).not.toBe(w1.id)
      expect(shim(13, { ...named, harness_session: S2, ...(origin ? { harness_origin: S } : {}), ticket }).endpoint.id).toBe(w1.id)
      expect(hook(13, { harness_session: S2 }).endpoint.id).toBe(w1.id)
      tool(w1.id, 13, S2)
      expect(core.whoami(w1.id)).toMatchObject({ address: "local/w1", parent: lead.address })
      expect(core.list({ all: true }).find((view) => view.id === w1.id)?.presence).not.toBe("hibernated")
      expect(core.inbox(w1.id).map((m) => m.body.text)).toEqual(["while stopped"])
      expect(
        core
          .localAgents()
          .filter((agent) => agent.harness_session === S2)
          .map((agent) => agent.id),
      ).toEqual([w1.id])
      expect(local(core)).toEqual(["local/lead", "local/w1"])
    })

  for (const reported of [false, true]) {
    test(`a ticket carries an earlier resume and its transcript when the shim ${reported ? "reports" : "omits"} the new id`, () => {
      const { core, hook, shim, named, w1 } = stopped()
      const ticket = core.wakeDue(w1.id)!.ticket!
      const fresh = hook(13, { harness_session: S2 }).endpoint
      expect(fresh.id).not.toBe(w1.id)
      const transcript = `/work/${S2}.jsonl`
      core.event(fresh.id, { kind: "session_start", summary: "resume", session_id: S2, transcript_path: transcript }, { transient: true, process: key(13) })
      expect(shim(13, { ...named, ticket, ...(reported ? { harness_session: S2 } : {}) }).endpoint.id).toBe(w1.id)
      expect(core.objLocalSource(w1.id)).toMatchObject({ session: S2, transcript })
      expect(core.objLocalSource(fresh.id)).toMatchObject({ session: null, transcript: null })
    })
  }

  test("a ticketed shim arriving first replaces the old id and drops its transcript only once", () => {
    const { core, hook, shim, tool, named, w1, sql } = stopped()
    sql.all("UPDATE endpoints SET harness_transcript = ? WHERE id = ?", `/work/${S}.jsonl`, w1.id)
    const ticket = core.wakeDue(w1.id)!.ticket!
    expect(shim(13, { ...named, ticket, harness_session: S2 }).endpoint.id).toBe(w1.id)
    expect(core.objLocalSource(w1.id)).toMatchObject({ session: S2, transcript: null })
    expect(hook(13, { harness_session: S }).endpoint.id).toBe(w1.id)
    tool(w1.id, 13, S)
    expect(core.objLocalSource(w1.id)).toMatchObject({ session: S2, transcript: null })
  })

  for (const via of ["ticket", "origin"] as const) {
    test(`a shim returning by ${via} takes no transcript from a hook that reported a different id`, () => {
      const { core, hook, shim, named, w1 } = stopped()
      const resume = via === "ticket" ? { ticket: core.wakeDue(w1.id)!.ticket! } : { harness_origin: S }
      const fresh = hook(13, { harness_session: "other" }).endpoint
      core.event(fresh.id, { kind: "tool", session_id: "other", transcript_path: "/work/other.jsonl" }, { transient: true, process: key(13) })
      expect(core.objLocalSource(fresh.id)).toMatchObject({ session: "other", transcript: "/work/other.jsonl" })
      expect(shim(13, { ...named, ...resume, harness_session: S2 }).endpoint.id).toBe(w1.id)
      expect(core.objLocalSource(w1.id)).toMatchObject({ session: S2, transcript: null })
      expect(core.objLocalSource(fresh.id)).toMatchObject({ session: null, transcript: null })
    })
  }

  test("a wake ticket without a new id gives a later hook no right to change it", () => {
    const { core, hook, shim, tool, named, w1 } = stopped()
    const ticket = core.wakeDue(w1.id)!.ticket!
    expect(shim(13, { ...named, ticket }).endpoint.id).toBe(w1.id)
    expect(hook(13, { harness_session: S2 }).endpoint.id).toBe(w1.id)
    tool(w1.id, 13, S2)
    expect(core.objLocalSource(w1.id)?.session).toBe(S)
  })

  test("a wrong ticket cannot carry the new id even when the claim reports its origin", () => {
    const { core, hook, shim, named, w1, sql } = stopped()
    const transcript = `/work/${S}.jsonl`
    sql.all("UPDATE endpoints SET harness_transcript = ? WHERE id = ?", transcript, w1.id)
    expect(core.wakeDue(w1.id)?.ticket).toMatch(/^kwt_/)
    const fresh = hook(13, { harness_session: S2 }).endpoint
    const fork = { ...named, harness_session: S2, harness_origin: S }
    expect(() => shim(13, { ...fork, ticket: `kwt_${"0".repeat(64)}` })).toThrow("unknown or spent")
    expect(core.objLocalSource(w1.id)).toMatchObject({ session: S, transcript })
    expect(hook(13, { harness_session: S2 }).endpoint.id).toBe(fresh.id)
  })

  for (const started of [false, true]) {
    test(`a return by origin carries the fork's id ${started ? "with" : "without"} an earlier resume on the hook endpoint`, () => {
      const { core, hook, shim, tool, named, w1, sql, dead } = stopped()
      sql.all("UPDATE endpoints SET harness_transcript = ? WHERE id = ?", `/work/${S}.jsonl`, w1.id)
      const fresh = hook(13, { harness_session: S2 }).endpoint
      expect(fresh.id).not.toBe(w1.id)
      const transcript = `/work/${S2}.jsonl`
      if (started)
        core.event(fresh.id, { kind: "session_start", summary: "resume", session_id: S2, transcript_path: transcript }, { transient: true, process: key(13) })
      expect(shim(13, { ...named, harness_session: S2, harness_origin: S }).endpoint.id).toBe(w1.id)
      const source = { session: S2, transcript: started ? transcript : null }
      expect(core.objLocalSource(w1.id)).toMatchObject(source)
      expect(core.objLocalSource(fresh.id)).toMatchObject({ session: null, transcript: null })
      expect(hook(13, { harness_session: S }).endpoint.id).toBe(w1.id)
      tool(w1.id, 13, S)
      expect(core.objLocalSource(w1.id)).toMatchObject(source)
      core.disconnect(w1.id)
      dead.add(13)
      expect(shim(14, { handle: "other", harness_session: S2 }).endpoint.id).toBe(w1.id)
      expect(core.objLocalSource(w1.id)).toMatchObject(source)
    })
  }

  test("a return by origin without its own session id cannot adopt the hook's id", () => {
    const { core, hook, shim, tool, named, w1, sql } = stopped()
    const transcript = `/work/${S}.jsonl`
    sql.all("UPDATE endpoints SET harness_transcript = ? WHERE id = ?", transcript, w1.id)
    const fresh = hook(13, { harness_session: S2 }).endpoint
    tool(fresh.id, 13, S2)
    expect(shim(13, { ...named, harness_origin: S }).endpoint.id).toBe(w1.id)
    expect(core.objLocalSource(w1.id)).toMatchObject({ session: S, transcript })
  })

  for (const renamed of [false, true]) {
    test(`a hook returning by origin ${renamed ? "updates a renamed" : "preserves an auto-named"} endpoint's session`, () => {
      const { core, hook, shim, tool, dead } = setup()
      const old = shim(10, { harness_session: S, derived: true }).endpoint
      tool(old.id, 10, S)
      if (renamed) core.rename(self(old.id), { handle: "lane" })
      core.disconnect(old.id)
      dead.add(10)
      expect(hook(13, { handle: "other", derived: true, harness_session: S2, harness_origin: S }).endpoint.id).toBe(old.id)
      expect(core.objLocalSource(old.id)?.session).toBe(renamed ? S2 : S)
    })
  }

  test("a codex return by origin keeps its old id and transcript until its next event", () => {
    const { core, lead, hook, shim, tool, dead } = setup()
    const named = { harness: "codex", handle: "w1", grant: core.grant(self(lead.id), { name: "w1" }).token }
    const w1 = shim(10, { ...named, harness_session: S }).endpoint
    const transcript = `/work/${S}.jsonl`
    core.event(w1.id, { kind: "tool", session_id: S, transcript_path: transcript }, { transient: true, process: key(10) })
    core.disconnect(w1.id)
    dead.add(10)
    const fresh = hook(13, { harness: "codex", harness_session: S2 }).endpoint
    expect(fresh.id).not.toBe(w1.id)
    tool(fresh.id, 13, S2)
    expect(shim(13, { ...named, harness_session: S2, harness_origin: S }).endpoint.id).toBe(w1.id)
    expect(core.objLocalSource(w1.id)).toMatchObject({ session: S, transcript })
    tool(w1.id, 13, S2)
    expect(core.objLocalSource(w1.id)).toMatchObject({ session: S2, transcript: null })
  })

  test("stopped under its default handle, a resume whose hooks walked to a suffix takes the handle back by its origin", () => {
    const ctx = setup()
    const { core, lead, hook, shim, tool, peer, dead, clock } = ctx
    const named = { handle: "claude-app", grant: core.grant(self(lead.id), { name: "claude-app" }).token }
    hook(10, { harness_session: S })
    const w1 = shim(10, { ...named, harness_session: S }).endpoint
    tool(w1.id, 10, S)
    const ref = JSON.stringify({ via: "claude-bg", harness: "claude-code", session: S, cwd: CWD, argv: ["claude", "--bg", "--resume", S] })
    core.brokerHibernate(w1.id, { wake: "claude-bg", ref })
    core.disconnect(w1.id)
    dead.add(10)
    core.send(peer.id, { to: "claude-app", body: "while stopped" })
    clock.now += 1000
    expect(hook(13, { harness_session: S2, derived: true }).endpoint.address).toBe("local/claude-app-2")
    expect(shim(13, { ...named, harness_session: S2, harness_origin: S }).endpoint.id).toBe(w1.id)
    expect(core.whoami(w1.id)).toMatchObject({ address: "local/claude-app", parent: lead.address })
    expect(core.inbox(w1.id).map((m) => m.body.text)).toEqual(["while stopped"])
  })

  test("stopped, a resume with no origin is another session and never takes its name", () => {
    const { core, hook, shim, named, w1 } = stopped()
    hook(13, { harness_session: S2 })
    expect(() => shim(13, { ...named, harness_session: S2 })).toThrow("grant refused")
    expect(core.whoami(w1.id).address).toBe("local/w1")
    expect(core.list({ all: true }).find((view) => view.id === w1.id)?.presence).toBe("hibernated")
  })

  test("a live holder of the name is never taken: a second session of the same id gets its own endpoint", () => {
    const { core, hook, w1 } = launched()
    const other = hook(14, { harness_session: S }).endpoint
    expect(other.id).not.toBe(w1.id)
    expect(core.whoami(w1.id).address).toBe("local/w1")
  })
})

describe("relink of a background session stranded on an auto-named root", () => {
  /** `w1`, placed by a narrowed grant, ended; its resume came up on a fresh root that reports the session's id */
  function stranded(report = true) {
    const ctx = setup()
    const { core, lead, hook, shim, tool, dead, clock } = ctx
    const grant = core.grant(self(lead.id), { name: "w1", out: ["tree:parent"] }).token
    const named = { handle: "w1", grant }
    hook(10, { harness_session: S })
    const w1 = shim(10, { ...named, harness_session: S }).endpoint
    tool(w1.id, 10, S)
    core.disconnect(w1.id)
    core.event(w1.id, { kind: "session_end" }, { transient: true, process: key(10) })
    dead.add(10)
    clock.now += (LIMITS.restartGraceS + 1) * 1000
    const fresh = hook(11, { harness_session: S2 }).endpoint
    if (report) tool(fresh.id, 11, S)
    return { ...ctx, grant, w1, fresh }
  }

  test("takes the grant-placed name, its parent and its caps", () => {
    const { core, lead, shim, grant, w1, fresh, dead, clock } = stranded()
    expect(core.whoami(fresh.id).parent).toBeNull()
    expect(core.relink(HUMAN)).toEqual({ relinked: [{ endpoint: fresh.id, from: "claude-app", to: "w1", by: "session", retired: w1.id }] })
    expect(core.whoami(fresh.id)).toMatchObject({ address: "local/w1", parent: lead.address })
    expect(() => core.send(fresh.id, { to: "peer", body: "out of scope" })).toThrow()
    expect(core.send(fresh.id, { to: "lead", body: "back" })).toBeTruthy()
    expect(local(core)).toEqual(["local/lead", "local/w1"])
    core.event(fresh.id, { kind: "session_end" }, { transient: true, process: key(11) })
    dead.add(11)
    clock.now += (LIMITS.restartGraceS + 1) * 1000
    expect(shim(12, { handle: "w1", grant, harness_session: S2 }).endpoint.id).toBe(fresh.id)
  })

  test("keeps its own caps as well as the grant's", () => {
    const { core, w1, fresh } = stranded()
    core.rulesSet(HUMAN, { endpoint: "claude-app", out: ["ep:peer"] })
    expect(core.relink(HUMAN).relinked[0]?.retired).toBe(w1.id)
    expect(() => core.send(fresh.id, { to: "peer", body: "the grant's caps" })).toThrow()
    expect(() => core.send(fresh.id, { to: "lead", body: "its own caps" })).toThrow()
  })

  test("the hook's next claim rehomes it the same way", () => {
    const { core, lead, hook, w1, fresh } = stranded(false)
    expect(hook(11, { harness_session: S }).endpoint.id).toBe(fresh.id)
    expect(core.whoami(fresh.id)).toMatchObject({ address: "local/w1", parent: lead.address })
    expect(core.whoami(w1.id).address).not.toBe("local/w1")
  })
})
