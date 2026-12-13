import { RelayError } from "@scp-dev/core"
import type { ChatLink, ChatStatus } from "./bridge"
import type { Database } from "./sqlite"

export const GRACE = 60_000
const PERIOD = 30_000
const RETENTION = 86_400_000

export interface ChatClock {
  now(): number
  after(ms: number, fn: () => void): () => void
}

export const monotonic: ChatClock = {
  now: () => performance.now(),
  after(ms, fn) {
    const timer = setTimeout(fn, ms)
    timer.unref()
    return () => clearTimeout(timer)
  },
}

type Owner = Pick<ChatLink, "hub" | "account" | "machine">
type Row = Owner & {
  chat: string
  endpoint: string
  source: string
  state: "active" | "stopped"
  endpoint_id: string | null
  stopped_at: number | null
}

export type Reservation = Row & {
  confirmBy: number
  rebindBy: number
  cancel?: () => void
}

const key = (row: Row) => [row.hub, row.account, row.machine, row.chat]
const where = "hub = ? AND account = ? AND machine = ? AND chat = ?"
export const ownsChat = (owner: Owner, row: Owner) => owner.hub === row.hub && owner.account === row.account && owner.machine === row.machine
export const missingChat = () => new RelayError("not_found", "no such chat")
export const unconfirmed = () => new RelayError("unavailable", "chat confirmation unavailable", 1)

/** All transitions are synchronous, including the second check after a network wait. */
export class ChatLaunches {
  private readonly rows = new Map<string, Reservation[]>()
  private periodic?: () => void
  private retry: (() => void) | null = null
  private backoff = 1000
  private closed = false

  constructor(
    private readonly db: Database,
    private readonly hooks: {
      link(): ChatLink | null
      route(chat: string): void
      cleanup(row: Reservation, expired: boolean): void
      admit(row: Reservation, state: "starting" | "ready"): void
      warn(): void
    },
    private readonly wall = Date.now,
    private readonly clock = monotonic,
    private readonly grace = GRACE,
  ) {
    db.exec(`CREATE TABLE IF NOT EXISTS broker_chat_launches (
      hub TEXT NOT NULL, account TEXT NOT NULL, machine TEXT NOT NULL, chat TEXT NOT NULL,
      endpoint TEXT NOT NULL, source TEXT NOT NULL, state TEXT NOT NULL,
      stopped_at INTEGER, endpoint_id TEXT,
      PRIMARY KEY (hub, account, machine, chat)
    )`)
    const deadline = clock.now() + grace
    for (const row of db.all<Row>("SELECT * FROM broker_chat_launches")) {
      const restored = { ...row, confirmBy: deadline, rebindBy: deadline }
      this.remember(restored)
      if (row.state === "stopped") {
        hooks.cleanup(restored, false)
        this.sweep(restored)
      } else this.watch(restored)
    }
  }

  private remember(row: Reservation) {
    const rows = this.rows.get(row.chat)
    if (rows) rows.push(row)
    else this.rows.set(row.chat, [row])
  }

  find(chat: string, owner?: Owner | null) {
    return this.rows.get(chat)?.find((row) => !owner || ownsChat(owner, row))
  }

  reserve({ hub, account, machine }: Owner, chat: string, endpoint: string, source: string): Reservation | undefined {
    const inserted = this.db.transaction(() => {
      const rows = this.db.all(
        `INSERT INTO broker_chat_launches (hub, account, machine, chat, endpoint, source, state)
         VALUES (?, ?, ?, ?, ?, ?, 'active') ON CONFLICT (hub, account, machine, chat) DO NOTHING RETURNING chat`,
        hub,
        account,
        machine,
        chat,
        endpoint,
        source,
      )
      if (!rows.length) return false
      this.hooks.route(chat)
      return true
    })
    if (!inserted) return
    const deadline = this.clock.now() + this.grace
    const row: Reservation = {
      hub,
      account,
      machine,
      chat,
      endpoint,
      source,
      state: "active",
      stopped_at: null,
      endpoint_id: null,
      confirmBy: deadline,
      rebindBy: deadline,
    }
    this.remember(row)
    this.watch(row)
    return row
  }

  private watch(row: Reservation) {
    const left = Math.min(row.confirmBy, row.rebindBy) - this.clock.now()
    if (left <= 0) this.stop(row, true)
    else row.cancel = this.clock.after(left, () => this.watch(row))
  }

  active(row: Reservation) {
    if (this.closed || row.state !== "active") return false
    if (this.clock.now() < Math.min(row.confirmBy, row.rebindBy)) return true
    this.stop(row, true)
    return false
  }

  require(row: Reservation, link: ChatLink | null): asserts link is ChatLink {
    if (!this.active(row)) throw missingChat()
    if (!link || link !== this.hooks.link() || !ownsChat(link, row)) throw unconfirmed()
  }

  spawned(row: Reservation) {
    row.rebindBy = Infinity
    row.confirmBy = this.clock.now() + this.grace
  }

  bind(row: Reservation, id: string) {
    if (!this.active(row) || (row.endpoint_id && row.endpoint_id !== id)) throw missingChat()
    if (!row.endpoint_id) {
      const bound = this.db.all(
        `UPDATE broker_chat_launches SET endpoint_id = ? WHERE ${where} AND state = 'active' AND endpoint_id IS NULL RETURNING chat`,
        id,
        ...key(row),
      )
      if (!bound.length) throw missingChat()
      row.endpoint_id = id
    }
    this.spawned(row)
  }

  stop(row: Reservation, expired = false) {
    if (this.closed || row.state === "stopped") return
    row.cancel?.()
    row.state = "stopped"
    row.stopped_at = this.wall()
    const persist = () => {
      try {
        this.db.all(`UPDATE broker_chat_launches SET state = 'stopped', stopped_at = ? WHERE ${where} AND state = 'active'`, row.stopped_at, ...key(row))
        this.sweep(row)
      } catch {
        this.hooks.warn()
        row.cancel = this.clock.after(1000, persist)
      }
    }
    persist()
    this.hooks.cleanup(row, expired)
  }

  private sweep(row: Reservation) {
    const left = row.stopped_at! + RETENTION - this.wall()
    if (left > 0) {
      row.cancel = this.clock.after(left, () => this.sweep(row))
      return
    }
    try {
      this.db.transaction(() => {
        this.db.all(`DELETE FROM broker_chat_launches WHERE ${where} AND state = 'stopped'`, ...key(row))
        this.db.all(
          `DELETE FROM obj_host_state WHERE key = ? AND NOT EXISTS (SELECT 1 FROM broker_chat_launches WHERE chat = ?)`,
          `hubchat:${row.chat}`,
          row.chat,
        )
      })
      const others = this.rows.get(row.chat)?.filter((r) => r !== row)
      if (others?.length) this.rows.set(row.chat, others)
      else this.rows.delete(row.chat)
    } catch {
      this.hooks.warn()
      row.cancel = this.clock.after(1000, () => this.sweep(row))
    }
  }

  async check(link: ChatLink, rows: Reservation[]) {
    let states: ChatStatus[]
    try {
      states = await link.sync(rows.map(({ chat, endpoint }) => ({ chat, endpoint })))
    } catch {
      if (!this.closed && link === this.hooks.link() && !this.retry) {
        this.retry = this.clock.after(this.backoff, () => {
          this.retry = null
          void this.reconcile(link)
        })
        this.backoff = Math.min(this.backoff * 2, 8000)
      }
      throw unconfirmed()
    }
    if (this.closed || link !== this.hooks.link()) throw unconfirmed()
    for (const [i, row] of rows.entries()) {
      if (!this.active(row)) continue
      const state = states[i]
      if (state === "stop" || state === "unknown") this.stop(row)
      else if (state === "starting" || state === "ready") {
        if (state === "ready") row.confirmBy = this.clock.now() + this.grace
        this.hooks.admit(row, state)
      }
    }
    return states
  }

  async connected(link: ChatLink) {
    this.periodic?.()
    this.retry?.()
    this.retry = null
    this.backoff = 1000
    const period = Math.min(PERIOD, Math.max(1, Math.floor(this.grace / 2)))
    const tick = () => {
      if (this.closed || link !== this.hooks.link()) return
      this.periodic = this.clock.after(period, tick)
      return this.reconcile(link)
    }
    await tick()
  }

  private async reconcile(link: ChatLink) {
    if (this.closed || link !== this.hooks.link()) return
    const rows: Reservation[] = []
    for (const chat of this.rows.keys()) {
      const row = this.find(chat, link)
      if (row && this.active(row)) rows.push(row)
    }
    const checks = []
    for (let i = 0; i < rows.length; i += 64) checks.push(this.check(link, rows.slice(i, i + 64)))
    const results = await Promise.allSettled(checks)
    if (link === this.hooks.link() && results.every((r) => r.status === "fulfilled")) this.backoff = 1000
  }

  close() {
    this.closed = true
    this.periodic?.()
    this.retry?.()
    for (const rows of this.rows.values()) for (const row of rows) row.cancel?.()
  }
}
