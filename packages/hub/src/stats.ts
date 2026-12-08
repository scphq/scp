import { HUMAN_HANDLE, one, type Sql, SYSTEM_HANDLE } from "@scp-dev/core"

export const WEEK_MS = 7 * 86_400_000
/** 1970-01-05, the first Monday after the epoch: week `n` starts at `MONDAY_MS + n * WEEK_MS` */
const MONDAY_MS = 4 * 86_400_000
/** the widest window of weekly counts an operator may ask for */
export const STATS_WEEKS_MAX = 26
const MIGRATION = "hub_stats"

/** the index of the ISO week (Monday 00:00 UTC) holding `ms` */
export const weekOf = (ms: number): number => Math.floor((ms - MONDAY_MS) / WEEK_MS)
export const weekStart = (week: number): number => MONDAY_MS + week * WEEK_MS

/** `2026-W49` for the ISO week starting at `start` */
export function isoWeek(start: number): string {
  const thursday = new Date(start + 3 * 86_400_000)
  const year = thursday.getUTCFullYear()
  const n = Math.floor((thursday.getTime() - Date.UTC(year, 0, 1)) / WEEK_MS) + 1
  return `${year}-W${String(n).padStart(2, "0")}`
}

/** one ISO week of the hub's counts */
export interface HubStatsWeek {
  week: string
  /** its Monday, `YYYY-MM-DD` */
  start: string
  /** messages the hub stored, notices left out */
  messages: number
  /** messages, requests and replies a bridge reported delivering on its own machine */
  local: number
}

/** one hub's aggregate numbers: counts only, never a body, address, label or name */
export interface HubStats {
  endpoints: {
    total: number
    agent: number
    human: number
    system: number
    online: number
    idle: number
    hibernated: number
    offline: number
  }
  /** endpoints seen within the last 1, 7 and 42 days; an agent idle past the hub's retention is gone and not counted */
  active: { d1: number; d7: number; d42: number }
  machines: { total: number; bridges: number; online: number; revoked: number }
  messages: {
    /** every count since `since` */
    total: number
    local: number
    /** the first day counted, null before anything was */
    since: string | null
    weekly: HubStatsWeek[]
  }
  deliveries: { pending: number }
  /** only on a hub that takes cross-account mail */
  cross_account?: { endpoints: number; inbox: number }
  /** held messages by state, only once the judge has held any */
  holds?: Record<string, number>
}

const day = (ms: number): string => new Date(ms).toISOString().slice(0, 10)

/** the weeks from `since` to now, oldest first, each with zero counts */
export function statsWeeks(since: number, now: number): HubStatsWeek[] {
  const out: HubStatsWeek[] = []
  for (let w = weekOf(since); w <= weekOf(now) && out.length <= STATS_WEEKS_MAX; w++) {
    const start = weekStart(w)
    out.push({ week: isoWeek(start), start: day(start), messages: 0, local: 0 })
  }
  return out
}

/** the numbers of a hub that never served a request */
export function emptyHubStats(since: number, now: number): HubStats {
  return {
    endpoints: { total: 0, agent: 0, human: 0, system: 0, online: 0, idle: 0, hibernated: 0, offline: 0 },
    active: { d1: 0, d7: 0, d42: 0 },
    machines: { total: 0, bridges: 0, online: 0, revoked: 0 },
    messages: { total: 0, local: 0, since: null, weekly: statsWeeks(since, now) },
    deliveries: { pending: 0 },
  }
}

/**
 * the weekly counters and the trigger that counts each stored message; on first run they take the messages still held, so a hub
 * reports its recent past at once. Idempotent, inside the caller's migration transaction
 */
export function migrateStats(sql: Sql, now: number): void {
  sql.all(`CREATE TABLE IF NOT EXISTS hub_stats (week INTEGER PRIMARY KEY, messages INTEGER NOT NULL DEFAULT 0, local INTEGER NOT NULL DEFAULT 0)`)
  sql.all(
    `CREATE TRIGGER IF NOT EXISTS hub_stats_message AFTER INSERT ON messages WHEN NEW.kind <> 'status' BEGIN
       INSERT INTO hub_stats (week, messages) VALUES ((NEW.created_at - ${MONDAY_MS}) / ${WEEK_MS}, 1)
       ON CONFLICT (week) DO UPDATE SET messages = messages + 1;
     END`,
  )
  if (one(sql, `SELECT 1 FROM relay_migrations WHERE name = ?`, MIGRATION)) return
  sql.all(
    `INSERT INTO hub_stats (week, messages) SELECT (created_at - ${MONDAY_MS}) / ${WEEK_MS} AS w, COUNT(*) FROM messages WHERE kind <> 'status' GROUP BY w
     ON CONFLICT (week) DO UPDATE SET messages = messages + excluded.messages`,
  )
  sql.all(`INSERT INTO relay_migrations (name, at) VALUES (?, ?)`, MIGRATION, now)
}

/** adds a frame's local deliveries, by the week of each */
export function countLocal(sql: Sql, ats: number[]): void {
  const weeks = new Map<number, number>()
  for (const at of ats) weeks.set(weekOf(at), (weeks.get(weekOf(at)) ?? 0) + 1)
  for (const [week, n] of weeks)
    sql.all(`INSERT INTO hub_stats (week, local) VALUES (?, ?) ON CONFLICT (week) DO UPDATE SET local = local + excluded.local`, week, n)
}

const table = (sql: Sql, name: string): boolean => !!one(sql, `SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?`, name)

/** the SQL half of {@link HubStats}: every query a single pass over one table or an index range, each answer one row or one per week or state */
export function hubStatsSql(
  sql: Sql,
  since: number,
  now: number,
): Pick<HubStats, "active" | "messages" | "deliveries" | "cross_account" | "holds"> & {
  endpoints: Pick<HubStats["endpoints"], "total" | "agent" | "human" | "system">
  machines: Pick<HubStats["machines"], "total" | "bridges" | "revoked">
} {
  const e = one<Record<"total" | "agent" | "human" | "system" | "d1" | "d7" | "d42" | "foreign", number | null>>(
    sql,
    `SELECT COUNT(*) AS total, SUM(kind = 'agent') AS agent, SUM(kind = 'human') AS human, SUM(kind = 'system') AS system,
       SUM(MAX(COALESCE(last_seen, created_at), COALESCE(mirrored_active, 0)) > ?) AS d1,
       SUM(MAX(COALESCE(last_seen, created_at), COALESCE(mirrored_active, 0)) > ?) AS d7,
       SUM(MAX(COALESCE(last_seen, created_at), COALESCE(mirrored_active, 0)) > ?) AS d42,
       SUM(substr(remote, 1, 1) = '@') AS "foreign"
     FROM endpoints WHERE handle NOT IN (?, ?)`,
    now - 86_400_000,
    now - 7 * 86_400_000,
    now - 42 * 86_400_000,
    HUMAN_HANDLE,
    SYSTEM_HANDLE,
  )!
  const m = one<{ total: number; bridges: number | null }>(sql, `SELECT COUNT(*) AS total, SUM(kind = 'bridge') AS bridges FROM machines`)!
  const revoked = one<{ n: number }>(sql, `SELECT COUNT(*) AS n FROM machine_tombstones WHERE name NOT IN (SELECT name FROM machines)`)!.n
  const pending = one<{ n: number }>(sql, `SELECT COUNT(*) AS n FROM deliveries WHERE acked_at IS NULL AND expires_at > ?`, now)!.n
  const sums = one<{ messages: number | null; local: number | null; first: number | null }>(
    sql,
    `SELECT SUM(messages) AS messages, SUM(local) AS local, MIN(week) AS first FROM hub_stats`,
  )!
  const weekly = statsWeeks(since, now)
  const byStart = new Map(weekly.map((w) => [w.start, w]))
  for (const row of sql.all<{ week: number; messages: number; local: number }>(
    `SELECT week, messages, local FROM hub_stats WHERE week >= ? AND week <= ? ORDER BY week`,
    weekOf(since),
    weekOf(now),
  )) {
    const w = byStart.get(day(weekStart(row.week)))
    if (w) Object.assign(w, { messages: row.messages, local: row.local })
  }
  const counted = one<{ at: number }>(sql, `SELECT at FROM relay_migrations WHERE name = ?`, MIGRATION)?.at ?? null
  const firsts = [sums.first === null ? null : weekStart(sums.first), counted].filter((v): v is number => v !== null)
  const out: ReturnType<typeof hubStatsSql> = {
    endpoints: { total: e.total ?? 0, agent: e.agent ?? 0, human: e.human ?? 0, system: e.system ?? 0 },
    active: { d1: e.d1 ?? 0, d7: e.d7 ?? 0, d42: e.d42 ?? 0 },
    machines: { total: m.total, bridges: m.bridges ?? 0, revoked },
    messages: { total: sums.messages ?? 0, local: sums.local ?? 0, since: firsts.length ? day(Math.min(...firsts)) : null, weekly },
    deliveries: { pending },
  }
  if (table(sql, "xinbox"))
    out.cross_account = { endpoints: e.foreign ?? 0, inbox: one<{ n: number }>(sql, `SELECT COUNT(*) AS n FROM xinbox`)!.n }
  if (table(sql, "judge_holds"))
    out.holds = Object.fromEntries(
      sql.all<{ state: string; n: number }>(`SELECT state, COUNT(*) AS n FROM judge_holds GROUP BY state ORDER BY state`).map((r) => [r.state, r.n]),
    )
  return out
}

/** a hub's numbers as an operator's fan-out got them: with the org's judge flag, or why it got none */
export type HubStatsAnswer = (HubStats & { judge?: boolean }) | { error: string }

/** the sums of many hubs' numbers, the hubs that gave none counted in `errors` */
export interface HubTotals {
  endpoints: number
  agents: number
  machines: number
  bridges: number
  messages: number
  local_messages: number
  deliveries_pending: number
  active_1d: number
  active_7d: number
  active_42d: number
  holds_held: number
  judged_orgs: number
  errors: number
}

/** sums hubs' numbers, and their weekly message counts into the weeks from `since` to now */
export function sumHubStats(
  hubs: HubStatsAnswer[],
  since: number,
  now: number,
): { hub: HubTotals; weekly: { week: string; start: string; messages: number; local_messages: number }[] } {
  const hub: HubTotals = {
    endpoints: 0,
    agents: 0,
    machines: 0,
    bridges: 0,
    messages: 0,
    local_messages: 0,
    deliveries_pending: 0,
    active_1d: 0,
    active_7d: 0,
    active_42d: 0,
    holds_held: 0,
    judged_orgs: 0,
    errors: 0,
  }
  const weekly = statsWeeks(since, now).map((w) => ({ week: w.week, start: w.start, messages: 0, local_messages: 0 }))
  const byStart = new Map(weekly.map((w) => [w.start, w]))
  for (const h of hubs) {
    if ("error" in h) {
      hub.errors++
      continue
    }
    hub.endpoints += h.endpoints.total
    hub.agents += h.endpoints.agent
    hub.machines += h.machines.total
    hub.bridges += h.machines.bridges
    hub.messages += h.messages.total
    hub.local_messages += h.messages.local
    hub.deliveries_pending += h.deliveries.pending
    hub.active_1d += h.active.d1
    hub.active_7d += h.active.d7
    hub.active_42d += h.active.d42
    hub.holds_held += h.holds?.held ?? 0
    if (h.judge) hub.judged_orgs++
    for (const w of h.messages.weekly) {
      const into = byStart.get(w.start)
      if (!into) continue
      into.messages += w.messages
      into.local_messages += w.local
    }
  }
  return { hub, weekly }
}
