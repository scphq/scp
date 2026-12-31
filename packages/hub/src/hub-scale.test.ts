// biome-ignore-all lint/suspicious/noExplicitAny: JSON-RPC results and frames are untyped wire data
import { Database } from "bun:sqlite"
import { beforeAll, describe, expect, test } from "bun:test"
import { doSql, PROTOCOL, type SqlStats } from "@scp-dev/core"
import { GRAPH_MINUTES_MAX, HUB_LIMITS, type HubConn, type HubGrant, type HubSocket, RelayHub } from "./hub"

const MACHINES = Number(process.env.SCALE_MACHINES ?? 10)
const PER_MACHINE = Number(process.env.SCALE_PER_MACHINE ?? 200)
const MESSAGES = Number(process.env.SCALE_MESSAGES ?? 50_000)
const UNREAD = 2000
const START = 1_800_000_000_000
const HOUR = 3_600_000

let sentTotal = 0

class Socket implements HubSocket {
  frames: any[] = []
  bytes = 0
  largest = 0
  constructor(
    public conn: HubConn,
    private readonly live: Set<Socket>,
  ) {}
  send(text: string): void {
    this.bytes += text.length
    sentTotal += text.length
    this.largest = Math.max(this.largest, text.length)
    const frame = JSON.parse(text)
    if (frame.id !== undefined) this.frames.push(frame)
  }
  close(): void {
    this.live.delete(this)
  }
}

const grant = (tokenId: string): HubGrant => ({ tokenId, userId: "org_1", actorId: "usr_1", expiresAt: START + 30 * 86_400_000, scoped: false, role: "owner" })

function view(machine: string, i: number): Record<string, unknown> {
  const root = i % 20 === 0
  const handle = `a${i}`
  const live = i % 10 === 0
  const active = live ? START : START - (i % 3 === 0 ? 30 * 60_000 : 6 * HOUR)
  return {
    address: `local/${handle}`,
    kind: "agent",
    harness: "claude-code",
    model: "opus",
    cwd: `/home/dev/${machine}/project-${i % 13}`,
    labels: { machine, role: "worker" },
    title: `task ${i} on ${machine}`,
    status: live ? { state: "working", note: "on it" } : null,
    presence: live ? "online" : "hibernated",
    last_seen: new Date(active).toISOString(),
    wake: live ? null : "hook:claude-bg",
    active_at: new Date(active).toISOString(),
    tree: root ? handle : `a${i - (i % 20)}`,
    parent_ep: root ? null : `a${i - (i % 20)}`,
    depth: root ? 0 : 1,
    parent_addr: null,
    rules: null,
    caps: null,
    incarnation: `${(i * 7919 + machine.length).toString(16).padStart(24, "0")}.0`,
  }
}

/** an org of `MACHINES` bridged machines of `PER_MACHINE` agents each and `MESSAGES` messages, on SQLite held to Durable Object limits */
async function scaleOrg() {
  const clock = { now: START - 60_000 }
  const db = new Database(":memory:")
  const raw = {
    all: <T>(query: string, ...params: any[]) => {
      if (!query.startsWith("EXPLAIN")) return db.query(query).all(...params) as T[]
      const statement = db.prepare(query)
      try {
        return statement.all(...params) as T[]
      } finally {
        statement.finalize()
      }
    },
  }
  const sql = doSql(raw, { plans: ["endpoints", "deliveries", "messages", "activity", "audit"] })
  const live = new Set<Socket>()
  const hub = new RelayHub({
    sql,
    hash: (value) => new Bun.CryptoHasher("sha256").update(value).digest("hex"),
    transaction: (fn) => db.transaction(fn)(),
    now: () => clock.now,
    sockets: () => [...live],
    save: () => {},
    limits: { ...HUB_LIMITS, machines: Infinity, endpoints: Infinity, sockets: Infinity, frameBytes: Infinity, storedBytes: Infinity },
  })
  hub.init({ user: "acme" })
  let nextId = 1
  const connect = (token: string) => {
    const socket = new Socket(RelayHub.connection(grant(token)), live)
    live.add(socket)
    return socket
  }
  const rpc = async (socket: Socket, method: string, params: unknown = {}) => {
    const id = nextId++
    await hub.message(socket, JSON.stringify({ jsonrpc: "2.0", id, method, params }))
    const frame = socket.frames.find((f) => f.id === id)
    if (!frame) throw new Error(`${method}: no response`)
    if (frame.error) throw new Error(`${method}: ${JSON.stringify(frame.error)}`)
    return frame.result
  }
  const mirror = async (socket: Socket, machine: string, views: unknown[], per = 100) => {
    const parts = Math.ceil(views.length / per)
    const id = `sync_${machine}_${nextId}`
    for (let p = 0; p < parts; p++) await rpc(socket, "mirror", { endpoints: views.slice(p * per, (p + 1) * per), sync: { id, part: p + 1, parts } })
  }
  const bridges = new Map<string, Socket>()
  const bridge = async (machine: string) => {
    const socket = connect(`tok_${machine}`)
    await rpc(socket, "hello", { protocol: PROTOCOL, machine, bridge: true })
    bridges.set(machine, socket)
    return socket
  }
  const names = Array.from({ length: MACHINES }, (_, m) => `m${m}`)
  for (const machine of names) {
    const socket = await bridge(machine)
    await mirror(
      socket,
      machine,
      Array.from({ length: PER_MACHINE }, (_, i) => view(machine, i)),
    )
    await rpc(socket, "subscribe", { after: 0 })
  }
  for (let i = 0; i < 200; i++) {
    const from = names[i % MACHINES]!
    const to = names[(i + 1) % MACHINES]!
    await rpc(bridges.get(from)!, "forward", {
      from: `a${(i * 20) % PER_MACHINE}`,
      params: { to: `${to}/a${((i * 7) % Math.floor(PER_MACHINE / 20)) * 20}`, body: `message ${i}` },
    })
    await rpc(bridges.get(from)!, "event", { from: `a${(i * 10) % PER_MACHINE}`, kind: "tool", tool: "Bash", summary: `step ${i}` })
  }
  db.transaction(() => {
    db.run(
      `INSERT INTO messages SELECT m.id || '~' || n.i, m.thread || '~' || n.i, NULL, m.kind, m.from_ep, m.to_addr, m.body, m.mime, m.data_class, m.attachments, m.hop,
         m.created_at, m.expires_at, m.sender_tty, m.require_reply, m.link_parent, m.via, m.topic_seq, m.obj, m.decision, m.choice, m.answered_at
       FROM messages m, (WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < ?) SELECT i FROM c) n`,
      [Math.ceil(MESSAGES / 200) - 1],
    )
    db.run(
      `INSERT INTO deliveries (message_id, endpoint, acked_at, expires_at)
       SELECT m.id, d.endpoint, CASE WHEN m.rowid % ? = 0 THEN NULL ELSE m.created_at END, m.expires_at
       FROM messages m JOIN deliveries d ON d.message_id = substr(m.id, 1, instr(m.id, '~') - 1) WHERE instr(m.id, '~') > 0`,
      [Math.max(1, Math.floor(MESSAGES / UNREAD))],
    )
    db.run(
      `INSERT INTO activity (at, endpoint, kind, tool, summary, agent) SELECT a.at, a.endpoint, a.kind, a.tool, a.summary, a.agent FROM activity a,
       (WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < 24) SELECT i FROM c)`,
    )
    db.run(
      `INSERT INTO audit (at, event, endpoint, ref, detail) SELECT a.at, a.event, a.endpoint, a.ref, a.detail FROM audit a,
       (WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < ?) SELECT i FROM c)`,
      [Math.ceil(MESSAGES / 1000)],
    )
    db.run(
      `INSERT INTO local_events (from_ep, to_ep, at) SELECT a.id, b.id, ? FROM (SELECT id FROM endpoints WHERE remote IS NOT NULL LIMIT 200) a,
       (SELECT id FROM endpoints WHERE remote IS NOT NULL LIMIT 100) b`,
      [START - 60_000],
    )
  })()
  clock.now = START
  const seeded = db.query(`SELECT COUNT(*) AS n, COUNT(*) - COUNT(acked_at) AS unread FROM deliveries`).get() as { n: number; unread: number }
  if (seeded.n < MESSAGES || seeded.unread < UNREAD / 2) throw new Error(`seeded ${seeded.n} deliveries, ${seeded.unread} unread`)
  const client = connect("tok_cli")
  await rpc(client, "hello", { protocol: PROTOCOL, machine: "cli", claim: { handle: "lead" } })
  for (let i = 0; i < 100; i++) {
    const worker = connect("tok_cli")
    await rpc(worker, "hello", { protocol: PROTOCOL, machine: "cli", claim: { handle: `w${i}` } })
    if (i < 50) await rpc(worker, "watch")
  }
  for (let i = 0; i < 20; i++) await rpc(bridges.get(names[i % MACHINES]!)!, "forward", { from: "a0", params: { to: "cli/lead", body: `for the lead ${i}` } })

  type Cost = Omit<SqlStats, "scans"> & { op: string; ms: number; sentBytes: number; largestFrame: number; scans: string[] }
  const costs: Cost[] = []
  /** runs `fn` and records the SQL it ran and the bytes every socket was sent meanwhile */
  const measure = async <T>(op: string, fn: () => Promise<T> | T): Promise<T> => {
    for (const socket of live) socket.largest = 0
    const before = sentTotal
    sql.reset()
    const started = performance.now()
    const result = await fn()
    const ms = performance.now() - started
    const stats = sql.reset()
    const sentBytes = sentTotal - before
    costs.push({ op, ms: Math.round(ms), ...stats, sentBytes, largestFrame: Math.max(0, ...[...live].map((s) => s.largest)) })
    return result
  }
  return { hub, db, sql, clock, live, connect, rpc, mirror, bridge, bridges, names, client, measure, costs }
}

describe(`an org at scale on Durable Object SQLite limits (${MACHINES} machines of ${PER_MACHINE} agents, ${MESSAGES} messages)`, () => {
  let org: Awaited<ReturnType<typeof scaleOrg>>
  beforeAll(async () => {
    org = await scaleOrg()
  }, 120_000)

  const cost = (op: string) => org.costs.find((c) => c.op === op)!

  test("every hosted path runs within the limits", async () => {
    const { rpc, measure, client, bridges, names, hub, bridge, mirror } = org
    const m0 = bridges.get("m0")!
    await measure("next alarm", () => hub.nextAlarm())
    await measure("client watch", () => rpc(client, "watch"))
    await measure("client snapshot", () => rpc(client, "snapshot"))
    await measure("client snapshot all", () => rpc(client, "snapshot", { all: true, historic: true }))
    await measure("client list", () => rpc(client, "list"))
    await measure("client list all", () => rpc(client, "list", { all: true, historic: true }))
    await measure("client log 1000", () => rpc(client, "log", { limit: 1000 }))
    await measure("client peers", () => rpc(client, "peers", { all: true, historic: true }))
    await measure("client peers current", () => rpc(client, "peers"))
    await measure("client machines", () => rpc(client, "machines"))
    await measure("client send", () => rpc(client, "send", { to: "m1/a20", body: "hello" }))
    await measure("client status", () => rpc(client, "status", { state: "working", note: "busy" }))
    const inbox = await measure("client inbox", () => rpc(client, "inbox", { wait_s: 0 }))
    expect(inbox.messages.length).toBeGreaterThan(0)
    expect(org.costs.at(-1)!.statements).toBeLessThan(10 * inbox.messages.length)
    await measure("bridge watch", () => rpc(m0, "watch"))
    await measure("bridge list", () => rpc(m0, "list"))
    await measure("bridge event", () => rpc(m0, "event", { from: "a10", kind: "tool", tool: "Bash", summary: "ls" }))
    await measure("bridge forward", () => rpc(m0, "forward", { from: "a20", params: { to: "m2/a40", body: "hi" } }))
    await measure("bridge mirror one change", () => rpc(m0, "mirror", { endpoints: [{ ...view("m0", 10), status: { state: "done", note: "done" } }] }))
    await measure("bridge mirror full resync", () =>
      mirror(
        m0,
        "m0",
        Array.from({ length: PER_MACHINE }, (_, i) => view("m0", i)),
      ),
    )
    await measure("bridge subscribe", () => rpc(m0, "subscribe", { after: 0 }))
    await measure("bridge close", () => {
      hub.closed(m0)
      org.live.delete(m0)
    })
    await measure("bridge reconnect hello", () => bridge("m0"))
    const fresh = await measure("new bridge hello", () => bridge(`m${names.length}`))
    expect(fresh.frames[0].result.endpoints.length).toBeGreaterThanOrEqual(MACHINES * (PER_MACHINE / 2))
    await measure("dashboard overview", () => hub.overview())
    await measure("dashboard graph", () => hub.graph(GRAPH_MINUTES_MAX))
    await measure("dashboard graph historic", () => hub.graph(GRAPH_MINUTES_MAX, { historic: true }))
    org.clock.now += 86_400_000
    await measure("alarm with sweep", () => hub.alarm(async () => true))
    if (process.env.SCALE_REPORT) {
      console.table(org.costs.map(({ scans, steps: _, ...c }) => ({ ...c, scans: scans.length })))
      for (const c of org.costs) for (const scan of c.scans) console.log(`${c.op} scans ${scan}`)
      for (const c of org.costs) if (process.env.SCALE_REPORT === c.op) console.log(c.op, c.steps)
      for (const c of org.costs) for (const step of c.steps) if (step.includes("token_hash=?")) console.log(`${c.op} walks ${step}`)
    }
  }, 120_000)

  test("a call about one endpoint runs a bounded number of statements however big the org", () => {
    for (const op of ["next alarm", "client send", "client status", "bridge event", "bridge forward", "bridge mirror one change"]) {
      expect(cost(op).statements).toBeLessThan(40)
      expect(cost(op).rows).toBeLessThan(40)
    }
  })

  test("a bridge hello reads every row it lists in one statement, not one per row", () => {
    for (const op of ["bridge reconnect hello", "new bridge hello"]) {
      expect(cost(op).statements).toBeLessThan(50)
      expect(cost(op).rows).toBeGreaterThanOrEqual(MACHINES * PER_MACHINE)
    }
  })

  test("the alarm check after every call and a watch's unread counts read only waking rows and unread deliveries", () => {
    const walks = (op: string) =>
      cost(op).steps.filter((step) => /endpoints_token \(token_hash=\?\)|^SEARCH deliveries USING INDEX deliveries_expires|deliveries_inbox$/.test(step))
    expect(walks("next alarm")).toEqual([])
    expect(walks("client watch")).toEqual([])
    expect(cost("next alarm").steps).toContain("SEARCH endpoints USING INDEX endpoints_waking (waking_until>?)")
    expect(cost("client watch").steps).toContain("SEARCH deliveries USING INDEX deliveries_unacked (expires_at>?)")
  })

  test("list, watch and peers find the agents they show through the indexes, never by a scan of every endpoint", () => {
    for (const op of [
      "client list",
      "client watch",
      "client snapshot",
      "client peers current",
      "bridge list",
      "bridge watch",
      "dashboard overview",
      "dashboard graph",
    ]) {
      const scans = cost(op).steps.filter((step) => step.startsWith("SCAN endpoints"))
      expect([op, scans]).toEqual([op, ["SCAN endpoints USING COVERING INDEX endpoints_other"]])
      expect(cost(op).steps).toEqual(
        expect.arrayContaining([
          "SEARCH endpoints USING INTEGER PRIMARY KEY (rowid=?)",
          "SEARCH endpoints USING COVERING INDEX endpoints_seen (<expr>>?)",
          "SEARCH endpoints USING INDEX endpoints_active_mirrored (<expr>>?)",
        ]),
      )
    }
  })

  test("a machine's bridge paths and every one-endpoint call read only the rows they touch, never every endpoint", () => {
    const ops = ["bridge subscribe", "bridge close", "bridge mirror full resync", "bridge mirror one change", "bridge reconnect hello"]
    ops.push("bridge event", "bridge forward", "client send", "client status", "client inbox")
    for (const op of ops) expect([op, cost(op).steps.filter((step) => /^SCAN endpoints|token_hash=\?/.test(step))]).toEqual([op, []])
    for (const op of ["bridge subscribe", "bridge close", "bridge mirror full resync"])
      expect(cost(op).steps).toContain("SEARCH endpoints USING INDEX endpoints_remote (remote>? AND remote<?)")
  })

  test("a full mirror reads the rows it names in one statement, not each again per row", () => {
    expect(cost("bridge mirror full resync").statements).toBeLessThan(PER_MACHINE / 2)
    expect(cost("bridge mirror one change").statements).toBeLessThan(10)
  })

  test("a fleet event is encoded once however many connections watch", async () => {
    const stringify = JSON.stringify
    let encodes = 0
    JSON.stringify = ((...args: Parameters<typeof stringify>) => {
      encodes++
      return stringify(...args)
    }) as typeof JSON.stringify
    try {
      await org.rpc(org.client, "status", { state: "waiting", note: "on review" })
    } finally {
      JSON.stringify = stringify
    }
    expect(encodes).toBeLessThan(20)
  })
})

const BIG_ROWS = (process.env.SCALE_BIG_ROWS ?? "8000,20000").split(",").map(Number)
const FRAME = 262_144

/** every frame a socket was sent, notifications too */
class Recorder extends Socket {
  all: any[] = []
  override send(text: string): void {
    super.send(text)
    this.all.push(JSON.parse(text))
  }
}

describe.each(BIG_ROWS)("one machine of %i rows", (rows) => {
  const clock = { now: START }
  const db = new Database(":memory:")
  const live = new Set<Socket>()
  const hub = new RelayHub({
    sql: { all: <T>(query: string, ...params: any[]) => db.query(query).all(...params) as T[] },
    hash: (value) => new Bun.CryptoHasher("sha256").update(value).digest("hex"),
    transaction: (fn) => db.transaction(fn)(),
    now: () => clock.now,
    sockets: () => [...live],
    save: () => {},
    limits: { ...HUB_LIMITS, machines: Infinity, endpoints: Infinity, sockets: Infinity, storedBytes: Infinity },
  })
  hub.init({ user: "acme" })
  let nextId = 1
  const connect = (token: string) => {
    const socket = new Recorder(RelayHub.connection(grant(token)), live)
    live.add(socket)
    return socket
  }
  const rpc = async (socket: Socket, method: string, params: unknown = {}) => {
    const id = nextId++
    await hub.message(socket, JSON.stringify({ jsonrpc: "2.0", id, method, params }))
    const frame = socket.frames.find((f) => f.id === id) ?? (socket as Recorder).all.find((f) => f.id === null && f.error)
    if (!frame) throw new Error(`${method}: no response`)
    if (frame.error) throw new Error(`${method}: ${JSON.stringify(frame.error)}`)
    return frame.result
  }
  const listed = (socket: Recorder, hello: any) =>
    hello.endpoints.length + socket.all.filter((f) => f.method === "endpoints").reduce((sum: number, f: any) => sum + f.params.endpoints.length, 0)
  const largest = (socket: Recorder) => Math.max(...socket.all.map((f) => JSON.stringify(f).length))

  test("a fresh bridge that asks for parts gets every row in frames within the hub's frame, and one that does not gets today's single list", async () => {
    for (let m = 0; m < 3; m++) {
      const small = connect(`tok_s${m}`)
      await rpc(small, "hello", { protocol: PROTOCOL, machine: `s${m}`, bridge: true })
      await rpc(small, "mirror", { endpoints: Array.from({ length: 50 }, (_, i) => view(`s${m}`, i)), full: true })
    }
    const big = connect("tok_big")
    await rpc(big, "hello", { protocol: PROTOCOL, machine: "big", bridge: true })
    const watcher = connect("tok_watch")
    await rpc(watcher, "hello", { protocol: PROTOCOL, machine: "watch", bridge: true, parts: true })
    watcher.all = []
    const views = Array.from({ length: rows }, (_, i) => view("big", i))
    const parts = Math.ceil(rows / 400)
    const mirrorStarted = performance.now()
    for (let p = 0; p < parts; p++)
      await rpc(big, "mirror", { endpoints: views.slice(p * 400, (p + 1) * 400), full: p === 0, sync: { id: "big", part: p + 1, parts } })
    const mirrorMs = performance.now() - mirrorStarted
    const announced = watcher.all.filter((f) => f.method === "endpoints" && f.params.sync)
    expect(announced.length).toBeGreaterThan(1)
    expect(largest(watcher)).toBeLessThanOrEqual(FRAME)

    const rss = process.memoryUsage().rss
    const paged = connect("tok_paged")
    let started = performance.now()
    const hello = await rpc(paged, "hello", { protocol: PROTOCOL, machine: "paged", bridge: true, parts: true })
    const pagedMs = performance.now() - started
    const pagedRss = process.memoryUsage().rss - rss
    expect(hello.follow).toEqual(["big"])
    expect(listed(paged, hello)).toBe(rows + 150)
    expect(largest(paged)).toBeLessThanOrEqual(FRAME)

    const single = connect("tok_single")
    started = performance.now()
    const whole = await rpc(single, "hello", { protocol: PROTOCOL, machine: "single", bridge: true })
    const singleMs = performance.now() - started
    expect(whole.endpoints.length).toBe(rows + 150)
    if (process.env.SCALE_REPORT)
      console.table({
        rows,
        mirrorMs: Math.round(mirrorMs),
        pagedHelloMs: Math.round(pagedMs),
        pagedFrames: paged.all.length,
        pagedLargestFrame: largest(paged),
        pagedBytes: paged.bytes,
        pagedRssDelta: pagedRss,
        announcedParts: announced.length,
        singleHelloMs: Math.round(singleMs),
        singleFrame: largest(single),
      })
  }, 120_000)
})
