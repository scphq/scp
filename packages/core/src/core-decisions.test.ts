import { Database } from "bun:sqlite"
import { expect, test } from "bun:test"
import { decisionBody, decisionParam, RelayCore } from "./core"
import { RelayError, type SendParams } from "./protocol"
import type { Sql, SqlValue } from "./sql"

const HUMAN = { kind: "human", tty: true } as const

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
  /** a send as the broker's entry makes it: decided first, then the core with what decided checked */
  const send = (from: string, params: SendParams, tty?: boolean) => {
    const { params: checked, decided } = core.decided(from, params)
    return core.send(from, checked, { ...(tty === undefined ? {} : { tty }), ...(decided ? { decided } : {}) })
  }
  const agent = core.claim({ handle: "a", harness: "claude-code" }).endpoint
  const human = core.claimHuman(true)
  const asked = send(agent.id, {
    to: "local/",
    kind: "request",
    decision: { title: "Pick", options: [{ id: "x", label: "X" }] },
    ...(ttl_s ? { ttl_s } : {}),
  })
  const answer = (params: Partial<SendParams> = {}) => send(human.id, { to: "local/a", kind: "reply", reply_to: asked.id, choice: "x", ...params }, true)
  const open = () => core.decisions(human.id).decisions.map((d) => d.id)
  return { core, clock, db, agent, human, asked, send, answer, open }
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
  expect(due.open()).toEqual([])

  const gone = setup()
  gone.clock.now += 15 * 86_400_000
  gone.core.sweep()
  expect(gone.db.query("SELECT COUNT(*) AS n FROM messages WHERE id = ?").get(gone.asked.id)).toEqual({ n: 0 })
  expect(code(gone.answer)).toBe("not_found")
})

test("the human answers an open decision after the sweep dropped the delivery it acknowledged, the inbox cap aside", () => {
  const { core, clock, db, human, asked, answer, open } = setup(30 * 86_400)
  expect(core.ack(human.id, [asked.deliveries[0]!.seq])).toBe(1)
  clock.now += 8 * 86_400_000
  core.sweep()
  expect(db.query("SELECT COUNT(*) AS n FROM deliveries").get()).toEqual({ n: 0 })
  expect(open()).toEqual([asked.id])
  const filler = core.claim({ handle: "filler", harness: "codex" }).endpoint
  for (let i = 0; i < 1000; i++) core.send(filler.id, { to: "local/a", body: `fill ${i}` })
  expect(code(() => core.send(filler.id, { to: "local/a", body: "one more" }))).toBe("inbox_full")
  expect(answer().id).toStartWith("msg_")
  expect(open()).toEqual([])
})

test("the reply grant admits the unverified human's answer to an asker that admits nothing else, whatever became of the delivery", () => {
  const { core, db, human, asked } = setup()
  core.rulesSet(HUMAN, { endpoint: "local/a", in: [] })
  const unverified = { tty: false, unverified: true }
  expect(code(() => core.send(human.id, { to: "local/a", body: "plain" }, unverified))).toBe("not_found")
  db.query("DELETE FROM deliveries WHERE message_id = ?").run(asked.id)
  const { params, decided } = core.decided(human.id, { to: "local/a", kind: "reply", reply_to: asked.id, choice: "x" })
  expect(core.send(human.id, params, { ...unverified, ...(decided ? { decided } : {}) }).id).toStartWith("msg_")
})

test("a reply to a decision goes to its sender alone, expiry binds every sender, and only the human's reply settles it", () => {
  const { core, send, agent, human, asked, answer, open, clock } = setup()
  const other = core.claim({ handle: "b", harness: "codex" }).endpoint
  expect(code(() => send(agent.id, { to: "local/", kind: "reply", reply_to: asked.id, body: "self" }))).toBe("invalid_params")
  expect(code(() => answer({ choice: null, body: "to b", to: "local/b" }))).toBe("invalid_params")
  expect(code(() => answer({ choice: null, body: "both", to: ["local/a", "local/b"] }))).toBe("invalid_params")
  expect(open()).toEqual([asked.id])
  expect(send(agent.id, { to: "local/a", kind: "reply", reply_to: asked.id, body: "a note to itself" }).id).toStartWith("msg_")
  expect(open()).toEqual([asked.id])
  clock.now += 7 * 86_400_000
  expect(code(() => send(agent.id, { to: "local/a", kind: "reply", reply_to: asked.id, body: "late" }))).toBe("not_found")
  expect(other.id).not.toBe(human.id)
})

test("a choice checked before the asker's handle moved to another endpoint is refused, and the decision stays open", () => {
  const { core, human, asked, open } = setup()
  const { params, decided } = core.decided(human.id, { to: "local/a", kind: "reply", reply_to: asked.id, choice: "x" })
  core.rename(HUMAN, { endpoint: "local/a", handle: "a-old" })
  const usurper = core.claim({ handle: "a", harness: "codex" }).endpoint
  expect(code(() => core.send(human.id, params, { tty: true, ...(decided ? { decided } : {}) }))).toBe("invalid_params")
  expect(core.inbox(usurper.id)).toEqual([])
  expect(open()).toEqual([asked.id])
})

test("a takeover of the asker re-homes its open decision, which the human then answers and the new row's wait returns", () => {
  const { core, clock, agent, human, asked, send, open } = setup()
  core.disconnect(agent.id)
  clock.now += 3_600_000
  const next = core.claim({ handle: "a2", harness: "claude-code" }).endpoint
  core.rename(HUMAN, { endpoint: "local/a2", handle: "a", take_over: true })
  expect(core.decisions(human.id).decisions.map((d) => [d.id, d.from.address])).toEqual([[asked.id, "local/a"]])
  const reply = send(human.id, { to: "local/a", kind: "reply", reply_to: asked.id, choice: "x" }, true)
  expect(open()).toEqual([])
  expect(core.replyTo(next.id, asked.id)?.id).toBe(reply.id)
})

test("the core takes a decision or a choice only from decided, never from its params", () => {
  const { core, db, agent, human, asked } = setup()
  const raw = { decision: { title: "Pick", options: [{ id: "x", label: "X" }] }, choice: "x" }
  const sent = core.send(agent.id, { to: "local/", kind: "request", body: "plain", ...raw } as SendParams)
  const reply = core.send(human.id, { to: "local/a", kind: "reply", reply_to: asked.id, body: "plain", ...raw } as SendParams, { tty: true })
  expect(db.query("SELECT decision, choice FROM messages WHERE id IN (?, ?)").all(sent.id, reply.id)).toEqual([
    { decision: null, choice: null },
    { decision: null, choice: null },
  ])
})

test("ask_wait takes a decision's answer from its human only, whatever became of the delivery", () => {
  const { core, db, agent, asked, send, answer } = setup()
  db.query("DELETE FROM deliveries WHERE message_id = ?").run(asked.id)
  expect(send(agent.id, { to: "local/a", kind: "reply", reply_to: asked.id, body: "not the human" }).id).toStartWith("msg_")
  expect(core.replyTo(agent.id, asked.id)).toBeNull()
  answer()
  expect(core.replyTo(agent.id, asked.id)?.choice).toBe("x")
})

test("a decision's strings are scanned one by one, and an id that names a credential kind leaves the body clean", () => {
  const { core, agent, human, send } = setup()
  const decision = { type: "bearer", title: "Internationalization", options: [{ id: "secret", label: "release-2026.12.13-build.4411" }] }
  const asked = send(agent.id, { to: "local/", kind: "request", decision })
  expect(send(human.id, { to: "local/a", kind: "reply", reply_to: asked.id, choice: "secret" }, true).id).toStartWith("msg_")
  expect(code(() => core.decided(agent.id, { to: "local/", kind: "request", decision: { ...decision, title: `token=${"a1".repeat(12)}` } }))).toBe(
    "secret_refused",
  )
})

test("a decision or a choice holding U+0000 or an unpaired surrogate is refused", () => {
  const { core, agent, human, asked } = setup()
  for (const title of ["a\0b", "a\ud800b", "a\udc00b"])
    expect(code(() => core.decided(agent.id, { to: "local/", kind: "request", decision: { title, options: [{ id: "x", label: "X" }] } }))).toBe(
      "invalid_params",
    )
  expect(code(() => core.decided(human.id, { to: "local/a", kind: "reply", reply_to: asked.id, choice: "x", body: "\ud800" }))).toBe("invalid_params")
  expect(core.decided(agent.id, { to: "local/", kind: "request", decision: { title: "ok 😀", options: [{ id: "x", label: "X" }] } }).decided).toBeDefined()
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
    "Ship it?\n\nline one\nline two\n\nOptions:\n- [now] Now (recommended) - users see it today\n- [later] Later\n\nRefs: PR 12, msg_abc\n\nAnswer with one option's id, or in your own words.",
  )
  expect(decisionBody(decisionParam({ title: "Go?", options: [{ id: "y", label: "Yes" }] }))).toBe(
    "Go?\n\nOptions:\n- [y] Yes\n\nAnswer with one option's id, or in your own words.",
  )
})
