import type { Sql, SqlValue } from "./sql"

/**
 * Durable Object SQLite's per-statement limits. The value cap is what local workerd enforces, below the documented 8 MB, so a
 * test that passes here passes there too.
 */
export const DO_SQL_LIMITS = {
  params: 100,
  statementBytes: 100_000,
  valueBytes: 2_000_000,
  likePatternBytes: 50,
} as const

export interface SqlStats {
  statements: number
  rows: number
  maxParams: number
  maxStatementBytes: number
  maxValueBytes: number
  /** with `plans`, each statement that walks a whole table (`table: statement`), once per statement text */
  scans: string[]
  /** with `plans`, each distinct step that reads one of those tables (`SCAN t ...` or `SEARCH t USING ...`) */
  steps: string[]
}

const bytes = (value: string): number => new TextEncoder().encode(value).length

const freshStats = (): SqlStats => ({ statements: 0, rows: 0, maxParams: 0, maxStatementBytes: 0, maxValueBytes: 0, scans: [], steps: [] })

/**
 * the `?` placeholders of `query` outside string literals and comments, each with whether a LIKE or GLOB pattern binds it; null when the
 * query numbers or names its parameters, which this does not map
 */
function placeholders(query: string): boolean[] | null {
  const marks: boolean[] = []
  let code = ""
  for (let i = 0; i < query.length; i++) {
    const c = query[i]!
    if (c === "'" || c === '"') {
      const end = query.indexOf(c, i + 1)
      i = end < 0 ? query.length : end
      code += " 0 "
    } else if (c === "-" && query[i + 1] === "-") {
      const end = query.indexOf("\n", i)
      i = end < 0 ? query.length : end
      code += " "
    } else if (c === "/" && query[i + 1] === "*") {
      const end = query.indexOf("*/", i + 2)
      i = end < 0 ? query.length : end + 1
      code += " "
    } else if (c === "?") {
      if (/\d/.test(query[i + 1] ?? "")) return null
      marks.push(/\b(LIKE|GLOB)[\s(]*$/i.test(code))
      code += c
    } else if ((c === ":" || c === "@" || c === "$") && /[A-Za-z_]/.test(query[i + 1] ?? "")) return null
    else code += c
  }
  return marks
}

/**
 * wraps `inner` so a statement Durable Object SQLite would refuse throws here too: more than 100 bound parameters, a statement over
 * 100 KB, a bound or returned value over the value cap, or a LIKE pattern over 50 bytes. `stats` counts what ran since the last reset;
 * with `plans`, it also names the statements whose query plan scans one of those tables.
 */
export function doSql(inner: Sql, options: { limits?: typeof DO_SQL_LIMITS; plans?: string[] } = {}): Sql & { stats: SqlStats; reset(): SqlStats } {
  const limits = options.limits ?? DO_SQL_LIMITS
  const watched = options.plans?.length ? new RegExp(`^(SCAN|SEARCH) (${options.plans.join("|")})\\b`) : null
  const planned = new Map<string, { scans: string[]; steps: string[] }>()
  const planOf = (query: string, params: SqlValue[]): { scans: string[]; steps: string[] } => {
    let plan = planned.get(query)
    if (!plan) {
      const rows = /^\s*(SELECT|UPDATE|DELETE|WITH)\b/i.test(query) ? inner.all<{ detail: string }>(`EXPLAIN QUERY PLAN ${query}`, ...params) : []
      const aliases = new Map<string, string>()
      for (const [, table, alias] of query.matchAll(/\b(?:FROM|JOIN)\s+(\w+)\s+(?:AS\s+)?(\w+)/gi))
        if (!/^(WHERE|ON|JOIN|LEFT|INNER|CROSS|INDEXED|NOT|GROUP|ORDER|LIMIT|SET|USING|WHEN|UNION|AND|OR)$/i.test(alias!)) aliases.set(alias!, table!)
      const named = (detail: string) => detail.replace(/^(SCAN|SEARCH) (\w+)/, (_, verb: string, name: string) => `${verb} ${aliases.get(name) ?? name}`)
      const steps = rows.flatMap((row) => {
        const detail = named(row.detail)
        return watched!.test(detail) ? [detail] : []
      })
      const text = query.replace(/\s+/g, " ").trim().slice(0, 160)
      plan = { steps, scans: steps.flatMap((step) => (step.startsWith("SCAN ") ? [`${step.split(" ")[1]}: ${text}`] : [])) }
      planned.set(query, plan)
    }
    return plan
  }
  let stats = freshStats()
  const fail = (what: string, query: string): never => {
    throw new Error(`${what} (Durable Object SQLite refuses this): ${query.replace(/\s+/g, " ").slice(0, 200)}`)
  }
  const valueBytes = (value: unknown): number => (typeof value === "string" ? bytes(value) : value instanceof Uint8Array ? value.byteLength : 0)
  return {
    get stats() {
      return stats
    },
    reset() {
      const was = stats
      stats = freshStats()
      return was
    },
    all<T>(query: string, ...params: SqlValue[]): T[] {
      const length = bytes(query)
      if (params.length > limits.params) fail(`${params.length} bound parameters, at most ${limits.params}`, query)
      if (length > limits.statementBytes) fail(`a ${length} byte statement, at most ${limits.statementBytes}`, query)
      const like = placeholders(query)
      if (!like) fail("numbered or named parameters, which doSql cannot check", query)
      let largest = 0
      params.forEach((param, i) => {
        const size = valueBytes(param)
        largest = Math.max(largest, size)
        if (size > limits.valueBytes) fail(`a ${size} byte parameter, at most ${limits.valueBytes}`, query)
        if (like![i] && size > limits.likePatternBytes) fail(`a ${size} byte LIKE pattern, at most ${limits.likePatternBytes}`, query)
      })
      const rows = inner.all<T>(query, ...params)
      if (/^\s*(CREATE|DROP|ALTER)\b/i.test(query)) planned.clear()
      for (const row of rows as Record<string, unknown>[])
        for (const value of Object.values(row)) {
          const size = valueBytes(value)
          largest = Math.max(largest, size)
          if (size > limits.valueBytes) fail(`a ${size} byte result value, at most ${limits.valueBytes}`, query)
        }
      if (watched) {
        const plan = planOf(query, params)
        for (const scan of plan.scans) if (!stats.scans.includes(scan)) stats.scans.push(scan)
        for (const step of plan.steps) if (!stats.steps.includes(step)) stats.steps.push(step)
      }
      stats.statements++
      stats.rows += rows.length
      stats.maxParams = Math.max(stats.maxParams, params.length)
      stats.maxStatementBytes = Math.max(stats.maxStatementBytes, length)
      stats.maxValueBytes = Math.max(stats.maxValueBytes, largest)
      return rows
    },
  }
}
