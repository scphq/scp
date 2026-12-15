import { OUTBOX_PER_SENDER, one, RelayError, type SendParams, type Sql } from "@scp-dev/core"

/** a forward kept while the hub is updating, sent once the bridge links again */
export interface OutboxEntry {
  seq: number
  /** the hub origin, account and machine of the bridge that kept it: it is sent only through a link as the same */
  hub: string
  account: string
  machine: string
  from: string
  clientId: string
  params: SendParams
  tty: boolean | null
  thread: string
  hop: number
  createdAt: number
  expiresAt: number
  /** the ttl_s its first send carried; every later try repeats it, so the hub sees the same message under the client_id */
  sentTtl: number | null
}

type Row = {
  seq: number
  hub: string
  account: string
  machine: string
  from_ep: string
  client_id: string
  params: string
  tty: number | null
  thread: string
  hop: number
  created_at: number
  expires_at: number
  sent_ttl: number | null
}

const MIGRATION = [
  `CREATE TABLE IF NOT EXISTS outbox (seq INTEGER PRIMARY KEY AUTOINCREMENT, hub TEXT NOT NULL, account TEXT NOT NULL, machine TEXT NOT NULL, from_ep TEXT NOT NULL, client_id TEXT NOT NULL, params TEXT NOT NULL, tty INTEGER, thread TEXT NOT NULL, hop INTEGER NOT NULL, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, sent_ttl INTEGER, unsure INTEGER NOT NULL DEFAULT 0, UNIQUE (from_ep, client_id))`,
  `CREATE INDEX IF NOT EXISTS outbox_expires ON outbox (expires_at)`,
]

const entry = (row: Row): OutboxEntry => ({
  seq: row.seq,
  hub: row.hub,
  account: row.account,
  machine: row.machine,
  from: row.from_ep,
  clientId: row.client_id,
  params: JSON.parse(row.params) as SendParams,
  tty: row.tty === null ? null : row.tty === 1,
  thread: row.thread,
  hop: row.hop,
  createdAt: row.created_at,
  expiresAt: row.expires_at,
  sentTtl: row.sent_ttl,
})

/** the broker's outbox, in its own table of the broker's database (SPEC section 14.2) */
export class Outbox {
  constructor(
    private readonly sql: Sql,
    private readonly perSender: number = OUTBOX_PER_SENDER,
  ) {
    for (const statement of MIGRATION) sql.all(statement)
  }

  /** the entry `from` keeps under `clientId`, if any */
  find(from: string, clientId: string): OutboxEntry | null {
    const row = one<Row>(this.sql, `SELECT * FROM outbox WHERE from_ep = ? AND client_id = ?`, from, clientId)
    return row ? entry(row) : null
  }

  /** keeps a forward; past the per-sender cap it is refused rate_limited, never dropped */
  add(item: Omit<OutboxEntry, "seq" | "sentTtl">): OutboxEntry {
    const earlier = this.find(item.from, item.clientId)
    if (earlier) return earlier
    const held = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM outbox WHERE from_ep = ?`, item.from)?.n ?? 0
    if (held >= this.perSender)
      throw new RelayError("rate_limited", `the hub is updating and ${held} messages from this endpoint already wait to be sent; try again once it is back`, 30)
    const row = one<{ seq: number }>(
      this.sql,
      `INSERT INTO outbox (hub, account, machine, from_ep, client_id, params, tty, thread, hop, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING seq`,
      item.hub,
      item.account,
      item.machine,
      item.from,
      item.clientId,
      JSON.stringify(item.params),
      item.tty === null ? null : item.tty ? 1 : 0,
      item.thread,
      item.hop,
      item.createdAt,
      item.expiresAt,
    )
    return { ...item, seq: row!.seq, sentTtl: null }
  }

  /** the oldest entry still within its ttl */
  next(now: number): OutboxEntry | null {
    const row = one<Row>(this.sql, `SELECT * FROM outbox WHERE expires_at > ? ORDER BY seq LIMIT 1`, now)
    return row ? entry(row) : null
  }

  /** drops and answers the entries whose ttl passed */
  expire(now: number): OutboxEntry[] {
    const rows = this.sql.all<Row>(`SELECT * FROM outbox WHERE expires_at <= ? ORDER BY seq`, now)
    if (rows.length) this.sql.all(`DELETE FROM outbox WHERE expires_at <= ?`, now)
    return rows.map(entry)
  }

  /** the ttl_s an entry is sent with from now on: what was left of it at its first try */
  pin(item: OutboxEntry, now: number): number {
    if (item.sentTtl !== null) return item.sentTtl
    const ttl = Math.max(1, Math.ceil((item.expiresAt - now) / 1000))
    this.sql.all(`UPDATE outbox SET sent_ttl = ? WHERE seq = ?`, ttl, item.seq)
    return ttl
  }

  /**
   * the hub refused the entry outright, so a later try may carry what is left of its ttl then; not after a try whose outcome was lost, which
   * the hub may have taken, so a retry must look the same to find it under its client_id
   */
  unpin(seq: number): void {
    this.sql.all(`UPDATE outbox SET sent_ttl = NULL WHERE seq = ? AND unsure = 0`, seq)
  }

  /** a try lost its answer: the hub may have taken it */
  unsure(seq: number): void {
    this.sql.all(`UPDATE outbox SET unsure = 1 WHERE seq = ?`, seq)
  }

  remove(seq: number): void {
    this.sql.all(`DELETE FROM outbox WHERE seq = ?`, seq)
  }

  size(): number {
    return one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM outbox`)?.n ?? 0
  }
}
