// biome-ignore-all lint/suspicious/noExplicitAny: JSON-RPC results and frames are untyped wire data
import { Database } from "bun:sqlite"
import { describe, expect, test } from "bun:test"
import { type CrossAccountLink, FakeJudgeClient, type JudgePolicy, PROTOCOL, RelayError, type SendResult, type Sql, type SqlValue } from "@scp-dev/core"
import { type HubConn, type HubDeps, RelayHub, type HubSocket } from "./hub"

const START = 1_800_000_000_000

class FakeSocket implements HubSocket {
  frames: any[] = []
  constructor(
    public conn: HubConn,
    private readonly live: Set<FakeSocket>,
  ) {}
  send(text: string): void {
    this.frames.push(JSON.parse(text))
  }
  close(): void {
    this.live.delete(this)
  }
  pushes(method: string): any[] {
    return this.frames.filter((f) => f.id === undefined && f.method === method).map((f) => f.params)
  }
}

const POLICY: JudgePolicy = {
  mode: "enforce",
  fail: "open",
  timeout_s: 5,
  model: { id: "openrouter/test/judge", effort: "medium", key_env: "JUDGE_API_KEY" },
  budget: { per_minute: Infinity, per_hour: Infinity },
  boundaries: [{ from: "*", to: "*" }],
}
const answer = (verdict: string) => JSON.stringify({ verdict, categories: verdict === "pass" ? [] : ["private"], reason: "test", redactions: [] })

function setup(reviews = true, crossAccount?: HubDeps["crossAccount"]) {
  const db = new Database(":memory:")
  const sql: Sql = { all: <T>(query: string, ...params: SqlValue[]) => db.query(query).all(...params) as T[] }
  const live = new Set<FakeSocket>()
  const judgeLogs: string[] = []
  const afterCommitErrors: Record<string, unknown>[] = []
  const clock = { now: START }
  const deps: HubDeps = {
    sql,
    reviews,
    ...(crossAccount ? { crossAccount } : {}),
    log: (event, fields) => {
      if (event === "relay_judge") judgeLogs.push(String(fields.line))
      if (event === "relay_after_commit_error") afterCommitErrors.push(fields)
    },
    hash: (value) => new Bun.CryptoHasher("sha256").update(value).digest("hex"),
    now: () => clock.now,
    sockets: () => [...live],
    save: () => {},
  }
  function start(transactional = true) {
    const hub = new RelayHub({ ...deps, ...(transactional ? { transaction: <T>(fn: () => T) => db.transaction(fn)() } : {}) })
    hub.init({ user: "ada" })
    return hub
  }
  const hub = start()
  let nextId = 1

  function connect(): FakeSocket {
    const socket = new FakeSocket(
      RelayHub.connection({ tokenId: "tok_a", userId: "usr_1", actorId: null, expiresAt: START + 3_600_000, scoped: false, role: null }),
      live,
    )
    live.add(socket)
    return socket
  }

  async function ok(socket: FakeSocket, method: string, params: unknown = {}): Promise<any> {
    const id = nextId++
    await hub.message(socket, JSON.stringify({ jsonrpc: "2.0", id, method, params }))
    const frame = socket.frames.find((f) => f.id === id)
    if (frame.error) throw new Error(`${method}: ${frame.error.data?.code} ${frame.error.message}`)
    return frame.result
  }

  async function bridge(machine: string, handle: string): Promise<FakeSocket> {
    const socket = connect()
    await ok(socket, "hello", { protocol: PROTOCOL, machine, bridge: true, topics: true })
    await ok(socket, "mirror", {
      full: true,
      endpoints: [{ address: `local/${handle}`, kind: "agent", harness: "test-harness", presence: "online", parent_ep: null, depth: 0 }],
    })
    await ok(socket, "subscribe", { after: 0 })
    return socket
  }

  const tables = () => db.query(`SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'judge_%'`).all()
  return { hub, connect, ok, bridge, tables, db, sql, judgeLogs, afterCommitErrors, clock, start }
}

async function waiting(count = 1) {
  const fixture = setup()
  const { hub, bridge, ok } = fixture
  const fake = new FakeJudgeClient(Array(count).fill(answer("hold")))
  hub.configureJudge(POLICY, { env: { JUDGE_API_KEY: "k" }, client: () => fake })
  const sender = await bridge("laptop", "impl")
  const recipient = await bridge("desk", "review")
  const send = (body: string, client_id?: string) => ok(sender, "forward", { from: "impl", params: { to: "desk/review", body, client_id } })
  const ids = await Promise.all(Array.from({ length: count }, async (_, i) => (await send(`review ${i}`)).held.hold_id as string))
  const delivered = () => recipient.pushes("deliver").map((p) => p.message.body.text)
  return { ...fixture, fake, ids, send, delivered }
}

async function topicPublish() {
  const contact = Promise.withResolvers<null>()
  let lookups = 0
  const link: CrossAccountLink = {
    self: { id: "org", handle: "ada" },
    contactByHandle: () => {
      lookups++
      return contact.promise
    },
    contactById: async () => null,
    contacts: async () => [],
    list: async () => [],
    deliver: async () => {
      throw new Error("unexpected send")
    },
    deliverTopic: async () => ({ reached: 0, queued: 0, refused: 0 }),
    gate: { egress: async () => ({ verdict: "pass" }), ingress: async () => ({ verdict: "pass" }) },
  }
  const { hub, bridge, ok, sql, afterCommitErrors, clock } = setup(true, link)
  const sender = await bridge("laptop", "impl")
  const recipient = await bridge("desk", "review")
  const topic = "ada/#updates"
  await ok(sender, "topic_forward", { from: "impl", method: "topic_create", params: { topic, open: "all", subscribe: false } })
  await ok(recipient, "topic_forward", { from: "review", method: "subscribe", params: { topic } })
  sql.all("INSERT INTO topic_xsubs SELECT id, 'peer', 'remote', 'peer/far/reader', 0, 0, ? FROM topics WHERE name = 'updates'", START)
  const publish = () => ok(sender, "topic_forward", { from: "impl", method: "publish", params: { topic, body: "news", client_id: "post" } })
  return { hub, sql, recipient, link, contact, publish, afterCommitErrors, clock, lookups: () => lookups }
}

async function heldPublish() {
  const fixture = await topicPublish()
  fixture.hub.configureJudge(POLICY, { env: { JUDGE_API_KEY: "k" }, client: () => new FakeJudgeClient([answer("hold")]) })
  const held = await fixture.publish()
  return { ...fixture, id: held.held.hold_id as string }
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

describe("hub judge", () => {
  for (const [verdict, step, source] of [
    ["pass", "judge_sent", "model"],
    ["redact", "judge_sent", "model"],
    ["pass", "audit", "error"],
    ["redact", "audit", "model"],
    ["redact", "audit", "error"],
  ] as const) {
    const outcome = source === "error" ? `${verdict} after a judge error` : verdict
    for (const keyed of step === "audit" ? [true, false] : [true]) {
      test(`${outcome} ${keyed ? "with" : "without"} client_id returns the delivered message after a failed ${step} write`, async () => {
        const { hub, bridge, ok, sql, judgeLogs } = setup()
        const prefiltered = source === "error" && verdict === "redact"
        const body = prefiltered ? "email team@example.com" : "internal schedule"
        const redact = JSON.stringify({ verdict, categories: ["private"], reason: "test", redactions: [{ quote: "internal", kind: "private" }] })
        const reply = source === "error" ? new Error("judge unavailable") : verdict === "redact" ? redact : answer("pass")
        hub.configureJudge(POLICY, { env: { JUDGE_API_KEY: "k" }, client: () => new FakeJudgeClient([reply]) })
        const sender = await bridge("laptop", "impl")
        const recipient = await bridge("desk", "review")
        const send = () => ok(sender, "forward", { from: "impl", params: { to: "desk/review", body, client_id: keyed ? "retry" : undefined } })
        const delivered = () => recipient.pushes("deliver").map((p) => p.message.id)
        const statement = step === "judge_sent" ? "INSERT OR REPLACE INTO judge_sent" : "INSERT INTO audit"
        const event = source === "error" ? "judge_skipped" : "judge_redact"
        const all = sql.all
        sql.all = (query, ...params) => {
          if (query.includes(statement) && (step !== "audit" || params.includes(event))) {
            sql.all = all
            throw new TypeError(body)
          }
          return all(query, ...params)
        }

        const sent = await send()
        expect(sent.id).toBeString()
        expect(delivered()).toEqual([sent.id])
        expect(sent.duplicate).toBeUndefined()
        if (verdict === "redact") expect(sent.redacted).toEqual({ n: 1, kinds: [prefiltered ? "email" : "private"] })
        if (prefiltered) expect(recipient.pushes("deliver")[0].message.body.text).toBe("email [redacted email]")
        expect(judgeLogs).toHaveLength(1)
        expect(judgeLogs[0]).toContain(step)
        expect(judgeLogs[0]).toContain(sent.id)
        expect(judgeLogs[0]).toContain("TypeError")
        expect(judgeLogs[0]).not.toContain(body)
        if (keyed) {
          if (step === "audit") expect(sql.all("SELECT client_id FROM judge_sent")).toEqual([{ client_id: "retry" }])
          expect(await send()).toEqual({ ...sent, duplicate: true })
          expect(delivered()).toEqual([sent.id])
        }
      })
    }
  }

  test("after review recovery a judged send follows a session merge on the live core", async () => {
    const { hub, connect, ok } = setup(false)
    const fake = new FakeJudgeClient([answer("pass")])
    hub.configureJudge(POLICY, { env: { JUDGE_API_KEY: "k" }, client: () => fake })
    expect(hub.holds()).toEqual([])
    hub.enableReviews()
    const helper = connect()
    await ok(helper, "hello", { protocol: PROTOCOL, machine: "ci", claim: { handle: "helper" } })
    // biome-ignore-start lint/complexity/useLiteralKeys: run a local session repair during a hub send
    const core = hub["relay"]
    const identity = { harness: "claude-code", process: "pid:123:fixture" }
    const sender = core.claim({ ...identity, handle: "tool", harness_session: "one" }, { instance: "tool" }).endpoint.id
    const hook = { ...identity, handle: "coordinator", session: "env:team" }
    const survivor = core.joinSession(hook, hook.handle).id
    const sent = hub["judged"]().send(sender, { to: "helper", body: "hello" }, { machine: "ci" }, hub["deliverJudged"])
    // biome-ignore-end lint/complexity/useLiteralKeys: run a local session repair during a hub send
    const { merge } = core.sessionOperation(
      () => new Map([[sender, { connections: 1, wakers: 0, sessions: ["one"] }]]),
      (probe) => core.claim(hook, { transient: true, probe }),
    )
    expect(merge).toMatchObject({ retired: sender, survivor })
    const result = await sent
    expect(fake.calls).toBe(1)
    expect((await ok(helper, "inbox")).messages).toMatchObject([{ id: result.id, from: { endpoint: survivor } }])
  })

  test("without a policy, or with mode off, the hub holds no judge, makes no judge tables and delivers as before", async () => {
    for (const policy of [undefined, { ...POLICY, mode: "off" as const }]) {
      const { hub, bridge, ok, tables } = setup()
      const fake = new FakeJudgeClient([answer("hold")])
      hub.configureJudge(policy, { env: { JUDGE_API_KEY: "k" }, client: () => fake })
      const laptop = await bridge("laptop", "impl")
      const desk = await bridge("desk", "review")
      const sent = await ok(laptop, "forward", { from: "impl", params: { to: "desk/review", body: "please review", client_id: "first" } })
      expect(sent.held).toBeUndefined()
      expect(desk.pushes("deliver").map((p) => p.message.id)).toEqual([sent.id])
      expect(fake.calls).toBe(0)
      expect(tables()).toEqual([])
      expect(code(() => hub.holds())).toBe("not_found")
    }
  })

  test("keyed sends cache an absent hold table until the judge is configured", async () => {
    const { hub, bridge, ok, tables, sql } = setup()
    const sender = await bridge("laptop", "impl")
    await bridge("desk", "review")
    const all = sql.all
    let probes = 0
    sql.all = (query, ...values) => {
      if (query.includes("sqlite_master") && query.includes("judge_holds")) probes++
      return all(query, ...values)
    }
    const send = (client_id: string) => ok(sender, "forward", { from: "impl", params: { to: "desk/review", body: "news", client_id } })
    for (const key of ["a", "b", "c"]) await send(key)
    expect(tables()).toEqual([])
    expect(probes).toBe(1)
    hub.configureJudge(POLICY, { env: { JUDGE_API_KEY: "k" }, client: () => new FakeJudgeClient([answer("hold")]) })
    const { held } = await send("d")
    hub.configureJudge(undefined)
    expect((await send("d")).held.hold_id).toBe(held.hold_id)
  })

  test("keyed retries and sender counts search the sender index on existing stores", async () => {
    const { hub, sql, send } = await waiting()
    sql.all("DROP INDEX IF EXISTS judge_holds_sender")
    sql.all("CREATE INDEX IF NOT EXISTS judge_holds_open ON judge_holds(from_ep) WHERE state IN ('held', 'releasing')")
    hub.configureJudge(POLICY, { env: { JUDGE_API_KEY: "k" }, client: () => new FakeJudgeClient([answer("hold")]) })
    const all = sql.all
    const plans = new Map<string, string>()
    sql.all = (query, ...values) => {
      if (query.includes("FROM judge_holds") && query.includes("from_ep = ?")) {
        const plan = all<{ detail: string }>(`EXPLAIN QUERY PLAN ${query}`, ...values)
        plans.set(query.includes("COUNT(*)") ? "count" : "retry", plan.map((row) => row.detail).join(" "))
      }
      return all(query, ...values)
    }
    await send("news", "retry")
    expect(plans.get("retry")).toContain("SEARCH judge_holds USING INDEX judge_holds_sender (from_ep=? AND state=?)")
    expect(plans.get("count")).toContain("SEARCH judge_holds USING COVERING INDEX judge_holds_sender (from_ep=? AND state=?)")
    expect(sql.all("SELECT name FROM sqlite_master WHERE name = 'judge_holds_open'")).toHaveLength(1)
  })

  test("hold lists and expiry search the state index without sorting", async () => {
    const { hub, sql } = await waiting()
    const all = sql.all
    const plans: string[] = []
    sql.all = (query, ...values) => {
      if (query.startsWith("SELECT * FROM judge_holds WHERE state")) {
        const plan = all<{ detail: string }>(`EXPLAIN QUERY PLAN ${query}`, ...values)
        plans.push(plan.map((row) => row.detail).join(" "))
      }
      return all(query, ...values)
    }
    hub.holds("held")
    await hub.alarm(async () => true)
    const search = "SEARCH judge_holds USING INDEX judge_holds_state (state=?)"
    expect(plans).toEqual([search, search])
  })

  for (const mode of ["off", "absent", "restart"] as const) {
    test(`stored holds stay reviewable and expire without a judge (${mode})`, async () => {
      const { hub, clock, start, ids, delivered, send, fake } = await waiting(3)
      const review = mode === "restart" ? start() : hub
      review.configureJudge(mode === "off" ? { ...POLICY, mode } : undefined)
      const listed = review.holds("held").map((h) => h.id)
      expect(listed.sort()).toEqual([...ids].sort())
      expect(review.holdShow(ids[0]!).body).toBe("review 0")
      await review.holdRelease(ids[0]!, { by: "owner" })
      expect(review.holdRefuse(ids[1]!, "keep it here", "admin").state).toBe("refused")
      if (mode !== "restart") {
        await send("unjudged")
        expect(fake.calls).toBe(3)
      }
      clock.now += 8 * 86_400_000
      await review.alarm(async () => true)
      expect(review.holdShow(ids[2]!).state).toBe("expired")
      for (const id of ids) expect(review.holdShow(id).body).toBeUndefined()
      expect(delivered()).toEqual(mode === "restart" ? ["review 0"] : ["review 0", "unjudged"])
    })
  }

  for (const change of ["off", "absent", "shadow", "changed boundaries"] as const) {
    test(`a keyed retry stays held after a policy change (${change})`, async () => {
      const { hub, ids, delivered, send, clock } = await waiting()
      const id = ids[0]!
      if (change === "changed boundaries") hub.configureJudge({ ...POLICY, boundaries: [{ from: "other", to: "other" }] })
      else hub.configureJudge(change === "absent" ? undefined : { ...POLICY, mode: change })
      const retry = await send("review 0", id)
      const beforeRelease = delivered()
      await expect(send("different", id)).rejects.toThrow("invalid_params")
      expect(hub.holdShow(id).state).toBe("held")
      clock.now += 25 * 3_600_000
      await hub.holdRelease(id, { by: "owner" })
      expect(delivered()).toEqual(["review 0"])
      expect(beforeRelease).toEqual([])
      expect(retry).toMatchObject({ id, deliveries: [], held: { hold_id: id, side: "local" } })
      expect(hub.holdShow(id).state).toBe("released")
    })
  }

  test("a keyed retry with judging off cannot bypass an unconfirmed release", async () => {
    const { hub, ids, sql, delivered, send } = await waiting()
    const id = ids[0]!
    sql.all("UPDATE judge_holds SET state = 'releasing' WHERE id = ?", id)
    hub.configureJudge(undefined)
    expect((await send("review 0", id)).held).toEqual({ hold_id: id, side: "local" })
    expect(delivered()).toEqual([])
  })

  test("a keyed retry with judging off is scoped to the direct sender", async () => {
    const { hub, connect, ok } = setup()
    const join = async (handle: string) => {
      const socket = connect()
      await ok(socket, "hello", { protocol: PROTOCOL, machine: "ci", claim: { handle } })
      return socket
    }
    const sender = await join("impl")
    const other = await join("other")
    const recipient = await join("review")
    hub.configureJudge(POLICY, { env: { JUDGE_API_KEY: "k" }, client: () => new FakeJudgeClient([answer("hold")]) })
    const send = (socket: FakeSocket) => ok(socket, "send", { to: "review", body: "waiting", client_id: "same" })
    const held = await send(sender)
    expect(held.held.hold_id).toStartWith("hold_")
    hub.configureJudge(undefined)
    expect(await send(sender)).toEqual(held)
    const sent = await send(other)
    expect(sent.held).toBeUndefined()
    expect((await ok(recipient, "inbox")).messages).toMatchObject([{ id: sent.id }])
  })

  test("a keyed retry of a held publish with judging off reaches no subscribers", async () => {
    const { hub, id, publish, recipient, contact, lookups } = await heldPublish()
    contact.resolve(null)
    hub.configureJudge(undefined)
    expect(await publish()).toMatchObject({ held: { hold_id: id }, reached: 0 })
    expect(lookups()).toBe(0)
    expect(recipient.pushes("deliver")).toEqual([])
  })

  test("a release consumes the hold even if an earlier unjudged send already delivered it", async () => {
    const { hub, bridge, ok } = setup()
    const sender = await bridge("laptop", "impl")
    const recipient = await bridge("desk", "review")
    const send = () => ok(sender, "forward", { from: "impl", params: { to: "desk/review", body: "review", client_id: "retry" } })
    const first = await send()
    hub.configureJudge(POLICY, { env: { JUDGE_API_KEY: "k" }, client: () => new FakeJudgeClient([answer("hold")]) })
    const id = (await send()).held.hold_id
    expect(await hub.holdRelease(id, { by: "owner" })).toMatchObject({ id: first.id, duplicate: true })
    expect(hub.holdShow(id).state).toBe("released")
    expect(recipient.pushes("deliver")).toHaveLength(1)
  })

  test("a host without transactions refuses release before claiming the hold", async () => {
    const { start, ids, sql, delivered } = await waiting()
    const id = ids[0]!
    const hub = start(false)
    sql.all("CREATE TRIGGER reject_delivery BEFORE INSERT ON deliveries BEGIN SELECT RAISE(ABORT, 'storage failed'); END")
    const failure = await hub.holdRelease(id, { by: "owner" }).catch((error: unknown) => error)
    expect(hub.holdShow(id)).toMatchObject({ state: "held", body: "review 0" })
    expect(failure).toMatchObject({ code: "unavailable", message: "this host cannot release holds atomically" })
    expect(sql.all("SELECT id FROM messages WHERE body = 'review 0'")).toEqual([])
    expect(delivered()).toEqual([])
    sql.all("DROP TRIGGER reject_delivery")
    await start().holdRelease(id, { by: "owner" })
    expect(delivered()).toEqual(["review 0"])
  })

  for (const target of ["UPDATE OF state ON judge_holds WHEN NEW.state = 'released'", "INSERT ON judge_sent"]) {
    test(`a failed release rolls back the delivery and allows one retry (${target})`, async () => {
      const { hub, sql, clock, ids, delivered } = await waiting()
      const id = ids[0]!
      const release = () => hub.holdRelease(id, { by: "owner" })
      sql.all(`CREATE TRIGGER reject_release BEFORE ${target} BEGIN SELECT RAISE(ABORT, 'decision unavailable'); END`)
      await expect(release()).rejects.toThrow("decision unavailable")
      expect(delivered()).toEqual([])
      expect(sql.all("SELECT id FROM messages WHERE body = 'review 0'")).toEqual([])
      expect(sql.all("SELECT * FROM deliveries")).toEqual([])
      expect(sql.all("SELECT * FROM idempotency")).toEqual([])
      expect(sql.all("SELECT * FROM judge_sent")).toEqual([])
      expect(hub.holdShow(id)).toMatchObject({ state: "held", body: "review 0" })
      sql.all("DROP TRIGGER reject_release")
      hub.configureJudge(POLICY)
      await release()
      expect(hub.holdShow(id).body).toBeUndefined()
      clock.now += 25 * 3_600_000
      hub.configureJudge(POLICY)
      await expect(release()).rejects.toMatchObject({ code: "not_found" })
      expect(delivered()).toEqual(["review 0"])
    })
  }

  for (const step of ["observe", "surface", "route", "judge notice push"] as const) {
    test(`a direct forward keeps its committed result on a RelayError during ${step}`, async () => {
      const { hub, bridge, ok, sql, afterCommitErrors } = setup()
      const sender = await bridge("laptop", "impl")
      const recipient = await bridge("desk", "review")
      const notice = step === "judge notice push"
      if (notice) hub.configureJudge(POLICY, { env: { JUDGE_API_KEY: "k" }, client: () => new FakeJudgeClient([answer("hold")]) })
      const forward = () => ok(sender, "forward", { from: "impl", params: { to: "desk/review", body: "news", client_id: "post" } })
      const error = new RelayError("unavailable", "news")
      const fail = () => {
        throw error
      }
      // biome-ignore lint/complexity/useLiteralKeys: inject only after the send transaction returns
      const core = hub["relay"]
      const send = core.send.bind(core)
      let committed: SendResult | undefined
      core.send = (...args) => {
        committed = send(...args)
        if (step === "observe") core.observe = fail
        else if (step === "judge notice push") {
          const delivery = core.delivery.bind(core)
          core.delivery = (seq) => {
            const row = delivery(seq)
            if (row?.recipient === args[0]) fail()
            return row
          }
        } else hub[step] = fail
        return committed
      }
      const first = await forward()
      const sent = notice ? await hub.holdRelease(first.held.hold_id, { by: "owner" }) : first
      expect(sent).toEqual(committed)
      expect(sent.id).toBeString()
      expect(sent.deliveries).toHaveLength(1)
      const methods = notice ? ["judge_notice"] : step === "surface" ? ["send", "surface"] : ["send"]
      expect(afterCommitErrors).toEqual(
        methods.map((method) => ({ account: "ada", method, error: error.name, ...(notice ? { hold: first.held.hold_id } : {}) })),
      )
      expect(await forward()).toMatchObject({ id: sent.id, duplicate: true })
      expect(sql.all("SELECT id FROM messages WHERE body = 'news'")).toEqual([{ id: sent.id }])
      if (notice) expect(recipient.pushes("deliver").map((p) => p.message.id)).toEqual([sent.id])
    })
  }

  test("a failed push after a release cannot reopen the hold", async () => {
    const { hub, ids, clock, sql } = await waiting()
    const id = ids[0]!
    const all = sql.all
    sql.all = (query, ...values) => {
      if (query.includes("SELECT m.*, d.seq AS seq, d.endpoint AS recipient")) throw new Error("push failed")
      return all(query, ...values)
    }
    expect((await hub.holdRelease(id, { by: "owner" })).id).toBeString()
    clock.now += 25 * 3_600_000
    hub.configureJudge(POLICY)
    expect(hub.holdShow(id).state).toBe("released")
    await expect(hub.holdRelease(id, { by: "admin" })).rejects.toMatchObject({ code: "not_found" })
    expect(sql.all("SELECT id FROM messages WHERE body = 'review 0'")).toHaveLength(1)
  })

  test("only startup recovers a local claim left behind by a rollback", async () => {
    const { hub, ids, start, sql, delivered } = await waiting()
    const id = ids[0]!
    sql.all("CREATE TRIGGER interrupt BEFORE UPDATE ON judge_holds WHEN OLD.state = 'releasing' BEGIN SELECT RAISE(ABORT, 'interrupted'); END")
    await expect(hub.holdRelease(id, { by: "owner" })).rejects.toThrow("interrupted")
    sql.all("DROP TRIGGER interrupt")
    hub.configureJudge(POLICY)
    expect(hub.holdShow(id).state).toBe("releasing")
    expect(delivered()).toEqual([])
    const restarted = start()
    expect(restarted.holdShow(id).state).toBe("held")
    await restarted.holdRelease(id, { by: "admin" })
    expect(delivered()).toEqual(["review 0"])
  })

  test("constructing a gate migrates an old hold table without startup recovery", async () => {
    const { hub, ids, sql, delivered } = await waiting()
    sql.all("ALTER TABLE judge_holds DROP COLUMN claim")
    hub.configureJudge(POLICY)
    await hub.holdRelease(ids[0]!, { by: "owner" })
    expect(delivered()).toEqual(["review 0"])
  })

  test("a legacy claim with unknown delivery cannot be retried and loses its body at expiry", async () => {
    const { start, ids, sql, clock, delivered } = await waiting()
    const id = ids[0]!
    sql.all("ALTER TABLE judge_holds RENAME TO original")
    sql.all(
      `CREATE TABLE judge_holds AS SELECT id, from_ep, params, origin, verdict, created_at, expires_at, 'releasing' AS state, by, resolved_at FROM original`,
    )
    const restarted = start()
    restarted.configureJudge(POLICY)
    const message = `delivery of ${id} is unconfirmed (expires at ${restarted.holdShow(id).expires_at})`
    await expect(restarted.holdRelease(id, { by: "owner" })).rejects.toMatchObject({ code: "not_found", message })
    expect(() => restarted.holdRefuse(id, "stop", "owner")).toThrow(message)
    expect(delivered()).toEqual([])
    clock.now += 8 * 86_400_000
    await restarted.alarm(async () => true)
    expect(restarted.holdShow(id).body).toBeUndefined()
    expect(sql.all("SELECT body FROM messages WHERE kind = 'status'")).toEqual([
      { body: `relay: your message held for review as ${id} expired with delivery unconfirmed` },
    ])
  })

  test("a claim that expires before the send transaction cannot deliver", async () => {
    const { hub, ids, sql, delivered } = await waiting()
    const id = ids[0]!
    sql.all("CREATE TRIGGER expire AFTER UPDATE ON judge_holds WHEN NEW.state = 'releasing' BEGIN UPDATE judge_holds SET expires_at = 0 WHERE id = NEW.id; END")
    await expect(hub.holdRelease(id, { by: "owner" })).rejects.toMatchObject({ code: "not_found" })
    expect(delivered()).toEqual([])
    await hub.alarm(async () => true)
    expect(hub.holdShow(id).state).toBe("expired")
  })

  for (const step of ["lookup", "egress", "cleanup"] as const) {
    test(`a failed contact ${step} settles a committed publish and leaves other subscribers reachable`, async () => {
      const { sql, link, recipient, publish, afterCommitErrors } = await topicPublish()
      sql.all("INSERT INTO topic_xsubs SELECT id, 'other', 'second', 'other/far/reader', 0, 0, ? FROM topics WHERE name = 'updates'", START + 1)
      link.contactByHandle = async (account) => {
        if (account === "peer" && step === "lookup") throw new TypeError("news")
        return { peerHandle: account, peerId: account, dir: "both", allow: [{ machine: "*", sel: "tree:root" }], limits: null }
      }
      link.gate.egress = async (_, ctx) => {
        if (ctx.peer === "peer" && step === "egress") throw new TypeError("news")
        return { verdict: "pass" }
      }
      const reached: string[] = []
      link.deliverTopic = async (contact) => {
        if (contact.peerHandle === "peer") return { reached: 0, queued: 0, refused: 1, gone: ["remote"] }
        reached.push(contact.peerHandle)
        return { reached: 1, queued: 0, refused: 0 }
      }
      if (step === "cleanup") sql.all("CREATE TRIGGER keep_sub BEFORE DELETE ON topic_xsubs BEGIN SELECT RAISE(ABORT, 'news'); END")
      const sent = await publish()
      expect(sent).toMatchObject({ reached: 2, queued: 0, refused: 1 })
      expect(await publish()).toEqual({ ...sent, duplicate: true })
      expect(reached).toEqual(["other"])
      expect(sql.all("SELECT id FROM messages WHERE body = 'news'")).toEqual([{ id: sent.id }])
      expect(recipient.pushes("deliver").map((p) => p.message.id)).toEqual([sent.id])
      expect(afterCommitErrors).toEqual([{ account: "ada", method: "publish", error: step === "cleanup" ? "SQLiteError" : "TypeError" }])
    })
  }

  test("a failed settlement write still answers the committed publish", async () => {
    const { sql, contact, publish, afterCommitErrors } = await topicPublish()
    contact.resolve(null)
    sql.all("CREATE TRIGGER reject_counts BEFORE UPDATE ON idempotency BEGIN SELECT RAISE(ABORT, 'news'); END")
    const sent = await publish()
    expect(sent).toMatchObject({ reached: 1, refused: 1 })
    expect(await publish()).toEqual({ ...sent, duplicate: true })
    expect(sql.all("SELECT id FROM messages WHERE body = 'news'")).toEqual([{ id: sent.id }])
    expect(afterCommitErrors).toEqual([{ account: "ada", method: "publish", error: "SQLiteError" }])
  })

  test("a keyed retry after a failed settlement restores the contact counts without delivering again", async () => {
    const { sql, link, recipient, publish, clock, afterCommitErrors } = await topicPublish()
    link.contactByHandle = async (account) => ({ peerHandle: account, peerId: account, dir: "both", allow: [{ machine: "*", sel: "tree:root" }], limits: null })
    let deliveries = 0
    link.deliverTopic = async () => {
      deliveries++
      return { reached: 1, queued: 0, refused: 0 }
    }
    sql.all("CREATE TRIGGER reject_counts BEFORE UPDATE ON idempotency BEGIN SELECT RAISE(ABORT, 'news'); END")
    const sent = await publish()
    expect(sent).toMatchObject({ reached: 2, queued: 0, refused: 0 })
    sql.all("DROP TRIGGER reject_counts")
    expect(await publish()).toEqual({ ...sent, duplicate: true })
    const saved = sql.all<{ result: string }>("SELECT result FROM idempotency WHERE client_id = 'post'")
    expect(JSON.parse(saved[0]!.result)).toEqual({ ...sent, deliveries: [] })
    clock.now += 11 * 60_000
    expect(await publish()).toEqual({ ...sent, duplicate: true })
    expect(deliveries).toBe(1)
    expect(recipient.pushes("deliver").map((p) => p.message.id)).toEqual([sent.id])
    expect(afterCommitErrors).toEqual([{ account: "ada", method: "publish", error: "SQLiteError" }])
  })

  test("a failed contact lookup after a held publish still returns the released message", async () => {
    const { hub, recipient, id, contact, sql, publish, afterCommitErrors } = await heldPublish()
    const pending = hub.holdRelease(id, { by: "owner" })
    contact.reject(new TypeError("news"))
    const sent = await pending
    expect(sent).toMatchObject({ reached: 1, refused: 1 })
    expect(afterCommitErrors).toEqual([{ account: "ada", method: "publish", hold: id, error: "TypeError" }])
    expect(hub.holdShow(id)).toMatchObject({ state: "released", by: "owner" })
    hub.configureJudge(undefined)
    expect(await publish()).toMatchObject({ id: sent.id, duplicate: true, reached: 1, refused: 1 })
    expect(sql.all("SELECT id FROM messages WHERE body = 'news'")).toEqual([{ id: sent.id }])
    expect(recipient.pushes("deliver").map((p) => p.message.id)).toEqual([sent.id])
  })

  test("a failed release audit still returns the committed publish and notifies the sender", async () => {
    const { hub, id, contact, sql, afterCommitErrors } = await heldPublish()
    contact.resolve(null)
    sql.all("CREATE TRIGGER reject_audit BEFORE INSERT ON audit WHEN NEW.event = 'judge_override' BEGIN SELECT RAISE(ABORT, 'news'); END")
    const sent = await hub.holdRelease(id, { by: "owner" })
    expect(hub.holdShow(id).state).toBe("released")
    expect(sql.all("SELECT id FROM messages WHERE body = 'news'")).toEqual([{ id: sent.id }])
    expect(sql.all("SELECT body FROM messages WHERE kind = 'status' AND body LIKE ?", `%${sent.id}%`)).toHaveLength(1)
    expect(afterCommitErrors).toEqual([{ account: "ada", method: "holdRelease", hold: id, error: "SQLiteError" }])
  })

  test("rebuilding the judge while a released publish waits on contacts excludes another reviewer", async () => {
    const { hub, recipient, id, contact, lookups } = await heldPublish()
    const pending = hub.holdRelease(id, { by: "owner" })
    expect(lookups()).toBe(1)
    hub.configureJudge(POLICY)
    try {
      await expect(hub.holdRelease(id, { by: "admin" })).rejects.toMatchObject({ code: "not_found" })
      expect(hub.holdShow(id)).toMatchObject({ state: "released", by: "owner" })
    } finally {
      contact.resolve(null)
      await pending
    }
    expect(lookups()).toBe(1)
    expect(recipient.pushes("deliver")).toHaveLength(1)
  })

  test("a failed publish decision rolls back the topic and never starts contact delivery", async () => {
    const { hub, recipient, id, sql, contact, lookups } = await heldPublish()
    contact.resolve(null)
    sql.all("CREATE TRIGGER reject_release BEFORE UPDATE ON judge_holds WHEN NEW.state = 'released' BEGIN SELECT RAISE(ABORT, 'no decision'); END")
    await expect(hub.holdRelease(id, { by: "owner" })).rejects.toThrow("no decision")
    expect(lookups()).toBe(0)
    expect(recipient.pushes("deliver")).toEqual([])
    expect(sql.all("SELECT seq FROM topics WHERE name = 'updates'")).toEqual([{ seq: 0 }])
    expect(sql.all("SELECT cursor FROM topic_xsubs")).toEqual([{ cursor: 0 }])
    expect(hub.holdShow(id).state).toBe("held")
    sql.all("DROP TRIGGER reject_release")
    await hub.holdRelease(id, { by: "admin" })
    expect(lookups()).toBe(1)
    expect(recipient.pushes("deliver")).toHaveLength(1)
  })

  test("a pass delivers, a hold waits until released, and a refused hold is never delivered", async () => {
    const { hub, bridge, ok } = setup()
    const fake = new FakeJudgeClient([answer("pass"), answer("hold"), answer("hold")])
    hub.configureJudge(POLICY, { env: { JUDGE_API_KEY: "k" }, client: () => fake })
    const laptop = await bridge("laptop", "impl")
    const desk = await bridge("desk", "review")
    const deliveredTexts = () => desk.pushes("deliver").map((p) => p.message.body.text)

    await ok(laptop, "forward", { from: "impl", params: { to: "desk/review", body: "build is green" } })
    expect(deliveredTexts()).toEqual(["build is green"])

    const held = await ok(laptop, "forward", { from: "impl", params: { to: "desk/review", body: "internal numbers" } })
    expect(held.deliveries).toEqual([])
    expect(held.held.side).toBe("local")
    expect(deliveredTexts()).toEqual(["build is green"])
    expect(hub.holds().map((h) => [h.id, h.from, h.to, h.state, h.categories])).toEqual([
      [held.held.hold_id, "ada/laptop/impl", ["ada/desk/review"], "held", ["private"]],
    ])
    const released = await hub.holdRelease(held.held.hold_id, { by: "owner@example.com" })
    expect(released.deliveries.map((d) => d.address)).toEqual(["ada/desk/review"])
    expect(deliveredTexts()).toEqual(["build is green", "internal numbers"])
    expect(laptop.pushes("deliver").map((p) => [p.endpoint, p.message.kind, p.message.body.text.includes("released")])).toEqual([
      ["laptop/impl", "status", true],
    ])

    const refused = await ok(laptop, "forward", { from: "impl", params: { to: "desk/review", body: "more internal numbers" } })
    expect(hub.holdRefuse(refused.held.hold_id, "keep it internal", "owner@example.com").state).toBe("refused")
    expect(deliveredTexts()).toEqual(["build is green", "internal numbers"])
    expect(laptop.pushes("deliver").at(-1).message.body.text).toContain("keep it internal")
    expect(code(() => hub.holdRefuse(refused.held.hold_id, "again", "owner@example.com"))).toBe("not_found")
    expect(fake.calls).toBe(3)
  })

  test("a direct client's held ask returns at once, and its unqualified address resolves on its machine", async () => {
    const { hub, connect, ok, bridge } = setup()
    const fake = new FakeJudgeClient([answer("hold")])
    hub.configureJudge(POLICY, { env: { JUDGE_API_KEY: "k" }, client: () => fake })
    await bridge("desk", "review")
    const helper = connect()
    await ok(helper, "hello", { protocol: PROTOCOL, machine: "ci", claim: { handle: "helper" } })
    const impl = connect()
    await ok(impl, "hello", { protocol: PROTOCOL, machine: "ci", claim: { handle: "impl" } })
    const asked = await ok(impl, "ask", { to: "helper", body: "the roadmap?", wait_s: 30 })
    expect(asked.held.hold_id).toStartWith("hold_")
    expect(asked.pending).toBeUndefined()
    expect(hub.holds()[0]!.to).toEqual(["ada/ci/helper"])
    await hub.holdRelease(asked.held.hold_id, { by: "owner@example.com" })
    expect((await ok(helper, "inbox")).messages.map((m: any) => [m.kind, m.body.text])).toEqual([["request", "the roadmap?"]])
  })

  test("a hold of a client's send or a bridge's forward never stores a decision or a choice", async () => {
    const { hub, connect, ok, bridge, db } = setup()
    const fake = new FakeJudgeClient([answer("hold"), answer("hold")])
    hub.configureJudge(POLICY, { env: { JUDGE_API_KEY: "k" }, client: () => fake })
    const laptop = await bridge("laptop", "impl")
    await bridge("desk", "review")
    const client = connect()
    await ok(client, "hello", { protocol: PROTOCOL, machine: "ci", claim: { handle: "cli" } })
    const raw = { decision: { title: "Pick", options: [{ id: "x", label: "X" }] }, choice: "x" }
    const sent = await ok(client, "send", { to: "desk/review", body: "client", ...raw })
    const forwarded = await ok(laptop, "forward", { from: "impl", params: { to: "desk/review", body: "bridge", ...raw } })
    const stored = db.query("SELECT id, params FROM judge_holds ORDER BY created_at, id").all() as { id: string; params: string }[]
    expect(stored.map((row) => row.id).sort()).toEqual([sent.held.hold_id, forwarded.held.hold_id].sort())
    for (const row of stored) expect(Object.keys(JSON.parse(row.params)).sort()).toEqual(["body", "client_id", "to"])
  })
})
