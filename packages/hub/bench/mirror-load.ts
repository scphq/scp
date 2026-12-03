// biome-ignore-all lint/suspicious/noExplicitAny: bench
import { Database } from "bun:sqlite"
import { PROTOCOL, type Sql, type SqlValue } from "@scp-dev/core"
import { HUB_LIMITS, type HubConn, type HubGrant, RelayHub, type HubSocket } from "../src/hub"

const OLD = Number(process.env.OLD ?? 6300)
const RECENT = Number(process.env.RECENT ?? 300)
const START = Date.now()
const clock = { now: START }
const db = new Database(":memory:")
const stats = { writes: 0, reads: 0 }
const sql: Sql = {
  all: <T>(query: string, ...params: SqlValue[]) => {
    if (/^\s*(INSERT|UPDATE|DELETE|REPLACE)\b/i.test(query)) stats.writes++
    else stats.reads++
    return db.query(query).all(...params) as T[]
  },
}
class Sock implements HubSocket {
  bytes = 0
  frames = 0
  last: any[] = []
  constructor(public conn: HubConn) {}
  send(text: string) {
    this.bytes += text.length
    this.frames++
    const f = JSON.parse(text)
    if (f.id !== undefined) this.last.push(f)
  }
  close() {
    live.delete(this)
  }
}
const live = new Set<Sock>()
const hub = new RelayHub({
  sql,
  hash: (v) => new Bun.CryptoHasher("sha256").update(v).digest("hex"),
  transaction: (fn) => db.transaction(fn)(),
  now: () => clock.now,
  sockets: () => [...live],
  save: () => {},
  log: () => {},
  limits: { ...HUB_LIMITS },
})
hub.init({ user: "org" })
const grant = (t: string): HubGrant => ({ tokenId: t, userId: "usr_1", actorId: null, expiresAt: START + 86_400_000, scoped: false, role: null })
let id = 1
async function call(s: Sock, method: string, params: unknown) {
  const n = id++
  await hub.message(s, JSON.stringify({ jsonrpc: "2.0", id: n, method, params }))
  const f = s.last.find((x) => x.id === n)
  if (f?.error) throw new Error(`${method}: ${JSON.stringify(f.error)}`)
  return f?.result
}
const iso = (ms: number) => new Date(ms).toISOString()
function view(i: number, kind: "old" | "live" | "recent"): any {
  const root = i % 20 === 0
  const handle = `${kind}-${i}`
  const parent = root ? null : `${kind}-${i - (i % 20)}`
  const active = kind === "old" ? START - (2 + (i % 40)) * 86_400_000 : kind === "recent" ? START - 7_200_000 : START
  return {
    address: `me/${handle}`,
    kind: "agent",
    harness: "claude-code",
    model: "opus",
    cwd: `/home/dev/work/project-${i % 13}`,
    labels: { machine: "big", role: "worker" },
    title: `working on task ${i} of the sprint`,
    status: kind === "live" ? { state: "working", note: "doing a thing" } : null,
    presence: kind === "live" ? "online" : "hibernated",
    last_seen: iso(active),
    wake: kind === "live" ? null : "hook:claude-bg",
    active_at: iso(active),
    tree: root ? handle : `${kind}-${i - (i % 20)}`,
    parent_ep: parent,
    depth: root ? 0 : 1,
    parent_addr: null,
    rules: null,
    caps: null,
    incarnation: `${(i * 7919).toString(16).padStart(24, "0")}.0`,
  }
}
function frames(views: any[], per = 400) {
  const out: any[] = []
  const parts = Math.ceil(views.length / per)
  for (let p = 0; p < parts; p++)
    out.push({ endpoints: views.slice(p * per, (p + 1) * per), full: p === 0, ...(parts > 1 ? { sync: { id: `sync_${id}`, part: p + 1, parts } } : {}) })
  return out
}
async function fullMirror(s: Sock, views: any[]) {
  const t = performance.now()
  let max = 0
  for (const f of frames(views)) {
    const a = performance.now()
    await call(s, "mirror", f)
    max = Math.max(max, performance.now() - a)
  }
  return { ms: performance.now() - t, maxFrameMs: max, bytes: JSON.stringify(views).length }
}
function snapshot() {
  return [...live].map((s) => ({ bytes: s.bytes, frames: s.frames }))
}
async function bridge(machine: string, n: number) {
  const s = new Sock(RelayHub.connection(grant(`tok_${machine}`)))
  live.add(s)
  const t = performance.now()
  await call(s, "hello", { protocol: PROTOCOL, machine, bridge: true })
  const hello = performance.now() - t
  const helloBytes = s.bytes
  const views = Array.from({ length: n }, (_, i) => ({ ...view(i, "live"), address: `me/${machine}-a${i}`, tree: null, parent_ep: null, depth: 0 }))
  await call(s, "mirror", { endpoints: views, full: true })
  await call(s, "subscribe", { after: 0 })
  return { s, hello, helloBytes }
}

const m2 = await bridge("m2", 10)
await bridge("m3", 10)
const big = new Sock(RelayHub.connection(grant("tok_big")))
live.add(big)
await call(big, "hello", { protocol: PROTOCOL, machine: "big", bridge: true })
const liveViews = Array.from({ length: 10 }, (_, i) => view(i * 20, "live"))
const oldViews = Array.from({ length: OLD }, (_, i) => view(i, "old"))
const recentViews = Array.from({ length: RECENT }, (_, i) => view(i, "recent"))
const before0 = snapshot()
const seed = await fullMirror(big, [...liveViews, ...oldViews])
console.log("seed full mirror (old broker, every hibernated row):", seed, "rows", liveViews.length + oldViews.length)
console.log("fan-out bytes to m2:", m2.s.bytes - before0[0]!.bytes)

const rounds = Number(process.env.ROUNDS ?? 3)
for (const [label, views] of [
  ["reconnect, every hibernated row", [...liveViews, ...oldViews]],
  ["reconnect, recent rows only", [...liveViews, ...recentViews]],
] as const) {
  for (let r = 0; r < rounds; r++) {
    hub.closed(big)
    live.delete(big)
    const s = new Sock(RelayHub.connection(grant("tok_big")))
    live.add(s)
    const b = snapshot()
    stats.writes = 0
    stats.reads = 0
    const t = performance.now()
    await call(s, "hello", { protocol: PROTOCOL, machine: "big", bridge: true })
    const hello = performance.now() - t
    const m = await fullMirror(s, views)
    const fan = m2.s.bytes - b[0]!.bytes
    console.log(label, {
      rows: views.length,
      helloMs: +hello.toFixed(1),
      mirrorMs: +m.ms.toFixed(1),
      maxFrameMs: +m.maxFrameMs.toFixed(1),
      sentBytes: m.bytes,
      fanoutBytesPerBridge: fan,
      sqlWrites: stats.writes,
      sqlReads: stats.reads,
    })
    Object.assign(big, s)
  }
}
const t = performance.now()
const m4 = await bridge("m4", 10)
console.log("new bridge hello", { ms: +(performance.now() - t).toFixed(1), helloMs: +m4.hello.toFixed(1), helloBytes: m4.helloBytes })
