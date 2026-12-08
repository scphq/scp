import { Database } from "bun:sqlite"
import { describe, expect, test } from "bun:test"
import { RelayCore } from "./core"
import { LIMITS, RelayError, type ScopeActor, type SendParams } from "./protocol"
import type { Sql, SqlValue } from "./sql"

const key = (pid: number) => `pid:${pid}:Thu-Oct-15-10:00:00-2026`
const HUMAN: ScopeActor = { kind: "human", tty: true }
const NO_TTY: ScopeActor = { kind: "human", tty: false }
const self = (id: string): ScopeActor => ({ kind: "endpoint", id, auth: "session" })

function setup() {
  const clock = { now: 1_800_000_000_000 }
  const db = new Database(":memory:")
  const sql: Sql = { all: <T>(query: string, ...params: SqlValue[]) => db.query(query).all(...params) as T[] }
  const core = new RelayCore(sql, {
    now: () => clock.now,
    hash: (value: string) => new Bun.CryptoHasher("sha256").update(value).digest("hex"),
    transaction: <T>(fn: () => T): T => db.transaction(fn)(),
  })
  core.migrate()
  const claim = (handle: string, pid: number) => ({ handle, harness: "claude-code", process: key(pid), session: key(pid), lineage: [key(pid), key(1)] })
  const hook = (handle: string, pid: number) => core.claim(claim(handle, pid), { transient: true }).endpoint
  const lead = hook("lead", 10)
  const peer = core.claim({ handle: "peer", harness: "codex" }).endpoint
  const send = (from: string, to: string) => {
    try {
      core.send(from, { to, body: "hi" })
      return "ok"
    } catch (error) {
      if (error instanceof RelayError) return error.code
      throw error
    }
  }
  return { core, clock, db, claim, hook, lead, peer, send }
}

function failure(fn: () => unknown): RelayError {
  try {
    fn()
  } catch (error) {
    if (error instanceof RelayError) return error
    throw error
  }
  throw new Error("no error")
}

describe("join under a parent", () => {
  test("a session links itself under a parent: the tree shows it and it takes on a worker's scope", () => {
    const { core, claim, peer, send } = setup()
    core.setPolicy({ rules: [], defaults: { child_default: "parent" } })
    const before = core.joinSession(claim("app", 20))
    expect(before.parent ?? null).toBeNull()
    expect(send(before.id, "peer")).toBe("ok")
    const joined = core.joinSession(claim("app", 20), undefined, "lead")
    expect(joined).toMatchObject({ id: before.id, parent: "local/lead", depth: 1 })
    expect(core.list({ all: true }).find((v) => v.id === before.id)?.parent).toBe("local/lead")
    expect(send(before.id, "lead")).toBe("ok")
    expect(send(before.id, peer.address)).toBe("not_found")
    const audit = core.log({}).find((row) => row.event === "adopt")
    expect(audit?.detail).toMatchObject({ by: "local/app", target: "local/app", parent: "local/lead" })
    expect(core.joinSession(claim("app", 20), undefined, "lead").parent).toBe("local/lead")
  })

  test("under the default inherit scope the linked session reaches only what its parent reaches", () => {
    const { core, claim, send } = setup()
    const root = core.joinSession(claim("app", 20))
    core.rulesSet(HUMAN, { endpoint: "lead", out: ["tree:children"], in: ["*"] })
    expect(send(root.id, "peer")).toBe("ok")
    const app = core.joinSession(claim("app", 20), undefined, "lead")
    expect(app.parent).toBe("local/lead")
    expect(send(app.id, "peer")).toBe("not_found")
  })

  test("its later root claims, after it went offline too, take back the linked endpoint", () => {
    const { core, clock, claim, hook } = setup()
    const app = core.joinSession(claim("app", 20), undefined, "lead")
    expect(hook("app", 20)).toMatchObject({ id: app.id, parent: "local/lead" })
    core.leaveSession(self(app.id))
    clock.now += 3_600_000
    expect(core.joinSession(claim("app", 21))).toMatchObject({ id: app.id, parent: "local/lead" })
  })

  test("refuses a parent it cannot reach, another parent and its own descendant", () => {
    const { core, claim, lead } = setup()
    core.rulesSet(self(lead.id), { in: [] })
    expect(failure(() => core.joinSession(claim("app", 20), undefined, "lead")).code).toBe("not_found")
    expect(core.list({ all: true }).find((v) => v.address === "local/app")).toBeUndefined()
    core.joinSession(claim("app", 20))
    core.joinSession(claim("other", 30), undefined, "peer")
    const err = failure(() => core.joinSession(claim("other", 30), undefined, "app"))
    expect(err.message).toContain("already sits under local/peer")
    const app = core.list({ all: true }).find((v) => v.address === "local/app")!
    core.adopt(HUMAN, { endpoint: "peer", parent: "local/app" })
    expect(failure(() => core.joinSession(claim("app", 20), undefined, "other")).message).toContain("its own descendant")
    expect(failure(() => core.joinSession(claim("app", 20), undefined, "app")).message).toContain("its own descendant")
    expect(core.whoami(app.id).parent ?? null).toBeNull()
  })
})

describe("a claim under a parent", () => {
  test("links a root claim under the parent as a join under does, and a later claim under it is a no-op", () => {
    const { core, claim } = setup()
    const app = core.claim({ ...claim("app", 20), under: "lead" }, { transient: true }).endpoint
    expect(app).toMatchObject({ parent: "local/lead", depth: 1 })
    expect(core.log({}).find((row) => row.event === "adopt")?.detail).toMatchObject({
      by: "local/app",
      auth: "session",
      target: "local/app",
      parent: "local/lead",
    })
    expect(core.claim({ ...claim("app", 20), under: "lead" }, { transient: true }).endpoint).toMatchObject({ id: app.id, parent: "local/lead" })
    expect(core.log({}).filter((row) => row.event === "adopt")).toHaveLength(1)
  })

  test("a refused link keeps the claim, audited claim_under_refused, and under is an address of at most 128 characters", () => {
    const { core, claim } = setup()
    const lone = core.claim({ ...claim("lone", 30), under: "nobody" }, { transient: true }).endpoint
    expect(lone.parent ?? null).toBeNull()
    expect(core.log({}).find((row) => row.event === "claim_under_refused")?.detail).toEqual({ target: "local/lone", under: "nobody", code: "not_found" })
    expect(failure(() => core.claim({ ...claim("long", 40), under: "x".repeat(129) })).code).toBe("too_large")
    expect(failure(() => core.claim({ ...claim("odd", 41), under: 5 as unknown as string })).code).toBe("invalid_params")
  })

  test("links under an agent outside its reach when it may message the root of that agent's tree", () => {
    const { core, claim, lead } = setup()
    const worker = core.claim({ handle: "worker", harness: "codex", grant: core.grant(self(lead.id), { name: "worker" }).token }).endpoint
    expect(worker.parent).toBe("local/lead")
    const app = core.claim({ ...claim("app", 20), under: "worker" }).endpoint
    expect(app).toMatchObject({ parent: "local/worker", depth: 2 })
    expect(core.linkPendingOf(app.id)).toEqual({})
  })

  test("stays refused when the agent's own inbound rules do not admit it", () => {
    const { core, claim, lead } = setup()
    core.claim({ handle: "worker", harness: "codex", grant: core.grant(self(lead.id), { name: "worker" }).token })
    core.rulesSet(HUMAN, { endpoint: "worker", in: [] })
    const app = core.claim({ ...claim("app", 20), under: "worker" }).endpoint
    expect(app.parent ?? null).toBeNull()
    expect(core.linkPendingOf(app.id).link_pending).toMatchObject({ under: "worker", code: "not_found" })
  })

  test("with rules of its own, a root links only under an agent it may message", () => {
    const { core, claim, lead } = setup()
    core.claim({ handle: "worker", harness: "codex", grant: core.grant(self(lead.id), { name: "worker" }).token })
    core.claim(claim("app", 20))
    core.rulesSet(HUMAN, { endpoint: "app", out: ["ep:lead"] })
    const app = core.claim({ ...claim("app", 20), under: "worker" }).endpoint
    expect(app.parent ?? null).toBeNull()
    expect(core.linkPendingOf(app.id).link_pending).toMatchObject({ under: "worker", code: "not_found" })
  })

  test("a link made another way, then undone, drops the pending request", () => {
    const { core, claim } = setup()
    const app = core.claim({ ...claim("app", 20), under: "later" }).endpoint
    core.adopt(HUMAN, { endpoint: "app", parent: "lead" })
    core.unlink(HUMAN, { endpoint: "app" })
    core.claim({ handle: "later", harness: "codex" })
    expect(core.retryUnder()).toEqual({ linked: [], refused: [] })
    expect(core.whoami(app.id).parent ?? null).toBeNull()
  })

  test("a refused link stays pending, audited once, links once the parent arrives, and a claim without under drops it", () => {
    const { core, claim, hook } = setup()
    const app = core.claim({ ...claim("app", 20), under: "later" }).endpoint
    expect(core.linkPendingOf(app.id)).toEqual({ link_pending: { under: "later", code: "not_found", message: expect.any(String) } })
    core.claim({ ...claim("app", 20), under: "later" })
    expect(core.retryUnder()).toEqual({ linked: [], refused: [] })
    expect(core.log({}).filter((row) => row.event === "claim_under_refused")).toHaveLength(1)
    hook("later", 30)
    expect(core.retryUnder()).toEqual({ linked: [{ address: "local/app", parent: "local/later" }], refused: [] })
    expect(core.whoami(app.id).parent).toBe("local/later")
    expect(core.linkPendingOf(app.id)).toEqual({})
    const other = core.claim({ ...claim("other", 40), under: "missing" }).endpoint
    core.claim(claim("other", 40))
    expect(core.linkPendingOf(other.id)).toEqual({})
    expect(core.retryUnder()).toEqual({ linked: [], refused: [] })
  })
})

describe("adopt", () => {
  test("the human at a terminal links a root, its subtree moving along", () => {
    const { core, claim, lead } = setup()
    const app = core.joinSession(claim("app", 20))
    core.adopt(HUMAN, { endpoint: "peer", parent: "app" })
    const result = core.adopt(HUMAN, { endpoint: "app", parent: "lead" })
    expect(result).toMatchObject({ parent: "local/lead", endpoint: { id: app.id, parent: "local/lead", depth: 1 } })
    const peer = core.list({ all: true }).find((v) => v.address === "local/peer")!
    expect(peer).toMatchObject({ parent: "local/app", depth: 2 })
    expect(core.scopeView(HUMAN, "peer").tree).toBe(lead.address)
    expect(core.log({}).find((row) => row.event === "adopt" && row.detail?.target === "local/app")?.detail).toMatchObject({
      by: "local/",
      auth: "tty",
      parent: "local/lead",
    })
  })

  test("the human without a terminal is refused; the human names the parent", () => {
    const { core } = setup()
    expect(failure(() => core.adopt(NO_TTY, { endpoint: "peer", parent: "lead" })).code).toBe("scope_refused")
    expect(failure(() => core.adopt(HUMAN, { endpoint: "peer" })).code).toBe("invalid_params")
    expect(core.list({ all: true }).find((v) => v.address === "local/peer")?.parent ?? null).toBeNull()
  })

  test("an agent with a terminal attached links under itself by default", () => {
    const { core, lead } = setup()
    expect(core.adopt(self(lead.id), { endpoint: "peer" }, { tty: true }).endpoint.parent).toBe("local/lead")
  })

  test("an agent adopts a local root under itself directly: the child takes on worker scope, audited adopt with the actor's auth", () => {
    const { core, lead, peer, send } = setup()
    core.setPolicy({ rules: [], defaults: { child_default: "parent" } })
    const result = core.adopt(self(lead.id), { endpoint: "peer" })
    expect(result).toMatchObject({ parent: "local/lead", endpoint: { id: peer.id, parent: "local/lead", depth: 1 } })
    expect(result.requested).toBeUndefined()
    expect(core.inbox(peer.id)).toEqual([])
    expect(core.log({}).find((row) => row.event === "adopt")?.detail).toEqual({ by: "local/lead", auth: "session", target: "local/peer", parent: "local/lead" })
    expect(core.log({}).find((row) => row.event === "adopt_request")).toBeUndefined()
    expect(send(peer.id, "lead")).toBe("ok")
    const other = core.claim({ handle: "other", harness: "cli" }).endpoint
    expect(send(peer.id, other.address)).toBe("not_found")
    expect(core.adopt(self(lead.id), { endpoint: "peer" })).toMatchObject({ parent: "local/lead", endpoint: { parent: "local/lead" } })
    expect(core.log({}).filter((row) => row.event === "adopt")).toHaveLength(1)
  })

  test("a shell inside the agent's harness (lineage auth) counts as the agent; the root of another tree moves over with its subtree", () => {
    const { core, lead } = setup()
    const app = core.claim({ handle: "app", harness: "codex" }).endpoint
    core.adopt(HUMAN, { endpoint: "peer", parent: "app" })
    expect(core.adopt({ kind: "endpoint", id: lead.id, auth: "lineage" }, { endpoint: "app" }).endpoint).toMatchObject({ id: app.id, parent: "local/lead" })
    expect(core.list({ all: true }).find((v) => v.address === "local/peer")).toMatchObject({ parent: "local/app", depth: 2 })
    expect(core.log({}).find((row) => row.event === "adopt" && row.detail?.target === "local/app")?.detail).toMatchObject({ auth: "lineage" })
    const tty = core.claim({ handle: "tty", harness: "cli" }).endpoint
    expect(core.adopt({ kind: "endpoint", id: lead.id, auth: "lineage" }, { endpoint: "tty" }, { tty: true }).endpoint).toMatchObject({
      id: tty.id,
      parent: "local/lead",
    })
  })

  test("refuses itself, its own ancestor, a subagent's endpoint, another parent, an unreachable child and a policy refusal", () => {
    const { core, hook, lead, peer } = setup()
    const refused = (endpoint: string, actor = self(lead.id)) => {
      const error = failure(() => core.adopt(actor, { endpoint }))
      return `${error.code}: ${error.message}`
    }
    expect(refused("lead")).toBe("scope_refused: an agent cannot adopt itself")
    expect(failure(() => core.adopt(self(lead.id), { endpoint: "peer", parent: "peer" })).code).toBe("scope_refused")
    expect(failure(() => core.adopt(self(lead.id), { endpoint: "local/" })).code).toBe("invalid_params")
    core.adopt(self(lead.id), { endpoint: "peer" })
    expect(refused("lead", self(peer.id))).toBe("scope_refused: local/lead sits above you: an agent cannot adopt its own ancestor")
    const sub = core.claim({ ...claim10(), subagent: { id: "aceb553c19f223c70", type: "Explore" } }, { transient: true }).endpoint
    core.unlink(HUMAN, { endpoint: sub.address })
    expect(refused(sub.address.replace(/^[a-z]+\//, ""), self(peer.id))).toBe(
      "scope_refused: local/lead-explore-aceb is a subagent's endpoint: it stays under its root",
    )
    const loose = hook("loose", 30)
    core.rulesSet(HUMAN, { endpoint: "loose", in: [] })
    expect(refused("loose")).toStartWith("not_found")
    core.rulesSet(HUMAN, { endpoint: "loose", in: ["*"] })
    core.setPolicy({ rules: [{ match: "ep:lead", send_to: [] }] })
    expect(refused("loose")).toStartWith("policy_refused")
    core.setPolicy({ rules: [] })
    expect(core.whoami(loose.id).parent ?? null).toBeNull()
    expect(core.log({}).filter((row) => row.event === "adopt" && row.detail?.target === "local/loose")).toEqual([])

    function claim10() {
      return { handle: "lead", harness: "claude-code", process: key(10), session: key(10), lineage: [key(10), key(1)] }
    }
  })

  test("a child under another parent is asked instead, through the send path; the recipient accepts a short id once it is a root", () => {
    const { core, lead, peer } = setup()
    core.rulesSet(HUMAN, { endpoint: "lead", in: ["*"], out: ["*"] })
    const other = core.claim({ handle: "other", harness: "cli" }).endpoint
    core.adopt(HUMAN, { endpoint: "peer", parent: other.address })
    const result = core.adopt(self(lead.id), { endpoint: "peer" })
    expect(result).toMatchObject({ parent: "local/lead", endpoint: { id: peer.id, parent: "local/other" } })
    expect(core.inbox(peer.id)[0]).toMatchObject({ id: result.requested, kind: "request", from: { endpoint: lead.id }, link: { parent: "local/lead" } })
    expect(core.inbox(peer.id)[0]!.body.text).toContain("You sit under local/other now")
    expect(core.inbox(peer.id)[0]!.body.text).toContain("swarm link accept <id>")
    expect(core.log({}).find((row) => row.event === "adopt_request")).toMatchObject({
      ref: result.requested,
      detail: { auth: "session", target: "local/peer", parent: "local/lead" },
    })
    expect(failure(() => core.linkAccept(self(peer.id), { id: result.requested })).message).toContain("already sits under local/other")
    expect(failure(() => core.adopt({ kind: "endpoint", id: lead.id, auth: "lineage" }, { endpoint: "peer" })).code).toBe("scope_refused")
    core.unlink(HUMAN, { endpoint: "peer" })
    expect(core.linkAccept({ kind: "endpoint", id: peer.id, auth: "self" }, { id: result.requested!.slice(-6) })).toMatchObject({
      endpoint: { parent: "local/lead", depth: 1 },
      parent: "local/lead",
    })
    expect(core.log({}).find((row) => row.event === "adopt" && row.detail?.request)).toMatchObject({
      ref: result.requested,
      detail: { request: result.requested, by: "local/peer", auth: "self" },
    })
  })

  test("only the recipient's own session accepts an authentic link request", () => {
    const { core, lead, peer } = setup()
    core.rulesSet(HUMAN, { endpoint: "lead", in: ["*"], out: ["*"] })
    core.adopt(HUMAN, { endpoint: "peer", parent: core.claim({ handle: "other", harness: "cli" }).endpoint.address })
    const { requested: id } = core.adopt({ kind: "endpoint", id: lead.id, auth: "self" }, { endpoint: "peer", parent: "lead" })
    core.unlink(HUMAN, { endpoint: "peer" })
    expect(failure(() => core.linkAccept(self(lead.id), { id })).code).toBe("not_found")
    expect(failure(() => core.linkAccept({ kind: "endpoint", id: peer.id, auth: "lineage" }, { id })).code).toBe("scope_refused")
    expect(failure(() => core.linkAccept(HUMAN, { id })).code).toBe("scope_refused")
    const ordinary = core.send(lead.id, { to: "peer", body: "link under me", kind: "request" })
    expect(failure(() => core.linkAccept(self(peer.id), { id: ordinary.id })).code).toBe("not_found")
    expect(failure(() => core.send(lead.id, { to: "peer", body: "x", link: { parent: "local/lead" } } as SendParams)).code).toBe("invalid_params")
    expect(core.whoami(peer.id).parent).toBeNull()
  })

  test("acceptance rechecks cycles, depth, existing placement, expiry and the sender", () => {
    const { core, lead, peer, clock, db } = setup()
    core.rulesSet(HUMAN, { endpoint: "lead", in: ["*"], out: ["*"] })
    const other = core.claim({ handle: "other", harness: "cli" }).endpoint
    core.adopt(HUMAN, { endpoint: "peer", parent: other.address })
    const { requested: id } = core.adopt(self(lead.id), { endpoint: "peer" })
    core.unlink(HUMAN, { endpoint: "peer" })
    core.adopt(HUMAN, { endpoint: "lead", parent: "peer" })
    expect(failure(() => core.linkAccept(self(peer.id), { id })).message).toContain("its own descendant")
    core.unlink(HUMAN, { endpoint: "lead" })
    db.query("UPDATE endpoints SET depth = ? WHERE id = ?").run(LIMITS.depthMax, lead.id)
    expect(failure(() => core.linkAccept(self(peer.id), { id })).message).toContain("deeper")
    db.query("UPDATE endpoints SET depth = 0 WHERE id = ?").run(lead.id)
    core.adopt(HUMAN, { endpoint: "peer", parent: other.address })
    expect(failure(() => core.linkAccept(self(peer.id), { id })).message).toContain("already sits under")
    core.unlink(HUMAN, { endpoint: "peer" })
    db.query("UPDATE endpoints SET kind = 'human' WHERE id = ?").run(lead.id)
    expect(failure(() => core.linkAccept(self(peer.id), { id })).code).toBe("invalid_params")
    clock.now += 86_400_001
    expect(failure(() => core.linkAccept(self(peer.id), { id })).code).toBe("not_found")
    expect(core.whoami(peer.id).parent).toBeNull()
  })

  test("refuses a cycle", () => {
    const { core } = setup()
    core.adopt(HUMAN, { endpoint: "peer", parent: "lead" })
    expect(failure(() => core.adopt(HUMAN, { endpoint: "lead", parent: "peer" })).message).toContain("its own descendant")
    expect(failure(() => core.adopt(HUMAN, { endpoint: "lead", parent: "lead" })).message).toContain("its own descendant")
  })

  test("a relay of one machine finds no parent on another machine and links nothing", () => {
    const { core, claim } = setup()
    expect(failure(() => core.adopt(HUMAN, { endpoint: "peer", parent: "me/desk/lead" })).code).toBe("not_found")
    expect(failure(() => core.joinSession(claim("app", 20), undefined, "me/desk/lead")).code).toBe("not_found")
    expect(core.list({ all: true }).map((v) => v.parent ?? null)).toEqual([null, null, null])
  })
})

describe("unlink", () => {
  test("the human puts a linked agent back to a root, with its subtree and without the child scope", () => {
    const { core, claim, send } = setup()
    core.setPolicy({ rules: [], defaults: { child_default: "parent" } })
    const app = core.joinSession(claim("app", 20), undefined, "lead")
    core.adopt(HUMAN, { endpoint: "peer", parent: "app" })
    expect(send(app.id, "peer")).toBe("ok")
    const result = core.unlink(HUMAN, { endpoint: "app" })
    expect(result).toMatchObject({ parent: "local/lead", endpoint: { id: app.id, parent: null, depth: 0 } })
    expect(core.list({ all: true }).find((v) => v.address === "local/peer")).toMatchObject({ parent: "local/app", depth: 1 })
    expect(core.scopeView(HUMAN, "app")).toMatchObject({ parent: null, tree: "local/app", caps: [] })
    expect(core.log({}).find((row) => row.event === "unlink")?.detail).toMatchObject({ target: "local/app", parent: "local/lead" })
    expect(failure(() => core.unlink(HUMAN, { endpoint: "app" })).code).toBe("invalid_params")
  })

  test("the agent itself only when the policy lets it", () => {
    const { core, claim } = setup()
    const app = core.joinSession(claim("app", 20), undefined, "lead")
    expect(failure(() => core.unlink(self(app.id))).code).toBe("scope_refused")
    expect(failure(() => core.unlink(NO_TTY, { endpoint: "app" })).code).toBe("scope_refused")
    core.setPolicy({ rules: [], defaults: { unlink: "self" } })
    expect(core.unlink(self(app.id)).endpoint.parent).toBeNull()
  })
})
