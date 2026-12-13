import { Database } from "bun:sqlite"
import { expect, test } from "bun:test"
import { decisionBody, decisionParam, RelayCore } from "./core"
import { RelayError, type SendParams } from "./protocol"
import type { Sql, SqlValue } from "./sql"

function setup(ttl_s?: number) {
  const clock = { now: 1_800_000_000_000 }
  const db = new Database(":memory:")
  const sql: Sql = { all: <T>(query: string, ...params: SqlValue[]) => db.query(query).all(...params) as T[] }
  const core = new RelayCore(sql, {
    now: () => clock.now,
    hash: (value) => new Bun.CryptoHasher("sha256").update(value).digest("hex"),
    transaction: (fn) => db.transaction(fn)(),
  })
  core.migrate()
  const agent = core.claim({ handle: "a", harness: "claude-code" }).endpoint
  const human = core.claimHuman(true)
  const asked = core.send(
    agent.id,
    core.decided(agent.id, {
      to: "local/",
      kind: "request",
      decision: { title: "Pick", options: [{ id: "x", label: "X" }] },
      ...(ttl_s ? { ttl_s } : {}),
    } as SendParams),
  )
  const answer = () =>
    core.send(human.id, core.decided(human.id, { to: "local/a", kind: "reply", reply_to: asked.id, choice: "x" } as SendParams), { tty: true })
  return { core, clock, db, human, asked, answer }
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

test("a decision is answered up to the millisecond before it expires, refused not_found at expiry and once purged", () => {
  const early = setup()
  early.clock.now += 7 * 86_400_000 - 1
  expect(early.answer().id).toStartWith("msg_")

  const due = setup()
  due.clock.now += 7 * 86_400_000
  expect(code(due.answer)).toBe("not_found")
  expect(due.core.decisions(due.human.id).decisions).toEqual([])

  const gone = setup()
  gone.clock.now += 15 * 86_400_000
  gone.core.sweep()
  expect(code(gone.answer)).toBe("not_found")
})

test("the human answers an open decision after the sweep dropped the delivery it acknowledged", () => {
  const { core, clock, db, human, asked, answer } = setup(30 * 86_400)
  expect(core.ack(human.id, [asked.deliveries[0]!.seq])).toBe(1)
  clock.now += 8 * 86_400_000
  core.sweep()
  expect(db.query("SELECT COUNT(*) AS n FROM deliveries").get()).toEqual({ n: 0 })
  expect(core.decisions(human.id).decisions.map((d) => d.id)).toEqual([asked.id])
  expect(answer().id).toStartWith("msg_")
  expect(core.decisions(human.id).decisions).toEqual([])
})

test("a decision's body lists its blocks in order and drops what is not set", () => {
  const full = decisionParam({
    type: "plan",
    title: " Ship\nit? ",
    context: "line one\nline two",
    options: [
      { id: "now", label: "Now", effect: "users see it today", recommended: true },
      { id: "later", label: "Later", recommended: false },
    ],
    refs: ["PR 12", "msg_abc"],
  })
  expect(full).toEqual({
    type: "plan",
    title: "Ship it?",
    context: "line one\nline two",
    options: [
      { id: "now", label: "Now", effect: "users see it today", recommended: true },
      { id: "later", label: "Later" },
    ],
    refs: ["PR 12", "msg_abc"],
  })
  expect(decisionBody(full)).toBe(
    "Ship it?\n\nline one\nline two\n\nOptions:\n- now: Now (recommended) - users see it today\n- later: Later\n\nRefs: PR 12, msg_abc\n\nAnswer with one option's id, or in your own words.",
  )
  expect(decisionBody(decisionParam({ title: "Go?", options: [{ id: "y", label: "Yes" }] }))).toBe(
    "Go?\n\nOptions:\n- y: Yes\n\nAnswer with one option's id, or in your own words.",
  )
})
