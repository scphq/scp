import { Database } from "bun:sqlite"
import type { ObjCaller, ObjPrincipalView } from "./obj-types"
import { type ObjEndpointState, type ObjHost, Objectives } from "./objectives"
import { RelayError } from "./protocol"
import type { Sql } from "./sql"

export interface World {
  sql: Sql
  host: ObjHost
  db: Database
  obj: Objectives
  reopen: (host?: ObjHost) => Objectives
  clock: { now: number }
  delivered: Parameters<ObjHost["deliver"]>[0][]
  emitted: number
  emittedSeqs: number[]
  failEmits: { left: number }
  human: ObjCaller
  agent: (id: string) => ObjCaller
  principals: Map<string, ObjPrincipalView>
  parents: Map<string, string>
  admins: Set<string>
  endpoints: Map<string, ObjEndpointState>
  requests: Parameters<ObjHost["request"]>[0][]
  chatsStarted: Parameters<ObjHost["startChat"]>[0][]
  purged: string[]
  chatsEnded: string[]
  chatMessages: Parameters<ObjHost["chatMessage"]>[0][]
  // biome-ignore lint/suspicious/noExplicitAny: results are read loosely in tests
  call: (caller: ObjCaller, method: string, params: Record<string, unknown>) => any
}

export function world(wrap: (sql: Sql) => Sql = (sql) => sql, db = new Database(":memory:")): World {
  const clock = { now: Date.parse("2026-12-09T12:00:00Z") }
  const principals = new Map<string, ObjPrincipalView>([
    ["ep_human", { id: "ep_human", kind: "human", address: "local/", name: "human" }],
    ["ep_bob", { id: "ep_bob", kind: "human", address: "local/bob", name: "bob" }],
  ])
  const parents = new Map<string, string>()
  const admins = new Set<string>()
  const endpoints = new Map<string, ObjEndpointState>()
  const requests: Parameters<ObjHost["request"]>[0][] = []
  const chatsStarted: Parameters<ObjHost["startChat"]>[0][] = []
  const purged: string[] = []
  const chatsEnded: string[] = []
  const chatMessages: Parameters<ObjHost["chatMessage"]>[0][] = []
  const delivered: Parameters<ObjHost["deliver"]>[0][] = []
  let emitted = 0
  const emittedSeqs: number[] = []
  const failEmits = { left: 0 }
  const host: ObjHost = {
    home: () => "local",
    localSqlite: true,
    isHome: (s) => s === "local" || s === "me",
    now: () => clock.now,
    hash: (v) => v,
    principal: (id) => principals.get(id) ?? null,
    resolve: (input) => {
      const handle = input.replace(/^local\//, "")
      for (const p of principals.values()) if (p.name === handle) return p.id
      return null
    },
    ancestors: (ep) => {
      const out: string[] = []
      let cur = parents.get(ep)
      while (cur) {
        out.push(cur)
        cur = parents.get(cur)
      }
      return out
    },
    authority: (a, b) => {
      let cur = parents.get(b)
      while (cur) {
        if (cur === a) return true
        cur = parents.get(cur)
      }
      return admins.has(`${a}>${b}`)
    },
    steward: (id) => id === "ep_human",
    myAgents: () => "all",
    endpoint: (id) => endpoints.get(id) ?? null,
    request: (d) => {
      if (d.to === "ep_down") throw new RelayError("unavailable", "the host store failed")
      if (!endpoints.has(d.to)) throw new RelayError("not_found", `no endpoint ${d.to}`)
      requests.push(d)
      return { id: `msg_${requests.length}` }
    },
    redact: (t) => t,
    startChat: (c) => chatsStarted.push(c),
    endChat: (c) => chatsEnded.push(c.chat),
    chatMessage: (m) => chatMessages.push(m),
    purgeThread: (t) => purged.push(t),
    secret: (t) => (t.includes("scp_t_secret") ? "scp_t_secret" : null),
    deliver: (d) => {
      if (d.text.includes("undeliverable")) throw new Error("the host store failed")
      delivered.push(d)
    },
    emit: (e) => {
      if (failEmits.left > 0) {
        failEmits.left--
        throw new Error("the host could not publish")
      }
      emitted++
      emittedSeqs.push(e.seq)
    },
  }
  const sql = wrap({ all: <T>(q: string, ...p: (string | number | null)[]) => db.query(q).all(...p) as T[] })
  const reopen = (next = host) => new Objectives(sql, (fn) => db.transaction(fn)(), next)
  const obj = reopen()
  obj.migrate()
  const agent = (id: string): ObjCaller => {
    if (!principals.has(id)) principals.set(id, { id, kind: "agent", address: `local/${id.slice(3)}`, name: id.slice(3) })
    return { principal: id, kind: "agent", steward: false }
  }
  return {
    host,
    db,
    obj,
    reopen,
    sql,
    clock,
    delivered,
    get emitted() {
      return emitted
    },
    emittedSeqs,
    failEmits,
    human: { principal: "ep_human", kind: "human", steward: true },
    agent,
    principals,
    parents,
    admins,
    endpoints,
    requests,
    chatsStarted,
    purged,
    chatsEnded,
    chatMessages,
    call: (caller, method, params) => obj.call(caller, method, params),
  }
}
