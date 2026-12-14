import type { ObjCond, ObjFilter, ObjOp, ObjSort } from "./obj-types"
import { RelayError } from "./protocol"

export const OBJ_FIELDS = new Set([
  "kind",
  "state",
  "state_category",
  "status",
  "priority",
  "estimate",
  "due",
  "start_on",
  "target_on",
  "created_at",
  "updated_at",
  "completed_at",
  "review",
  "reviewer",
  "owner",
  "agent",
  "creator",
  "labels",
  "members",
  "project",
  "parent",
  "item",
  "initiative",
  "cycle",
  "milestone",
  "space",
  "blocked",
  "blocking",
  "subscribed",
  "archived",
  "needs_human",
  "ext_key",
  "external",
])

/** an external filter value: `<system>:<id>` */
export const EXTERNAL_VALUE = /^([a-z0-9-]{1,32}):(.+)$/s
/** an import key */
export const EXT_KEY = /^[A-Za-z0-9][A-Za-z0-9._:/#-]{0,127}$/

const OPS = new Set<ObjOp>(["eq", "neq", "in", "nin", "lt", "lte", "gt", "gte", "null", "not_null", "under", "has", "has_any", "has_all"])
const FLAGS = new Set(["blocked", "blocking", "subscribed", "archived", "needs_human", "mine"])
const ALIASES: Record<string, string> = { ext: "ext_key", label: "labels", member: "members", category: "state_category", assignee: "agent", lead: "owner" }
export const SORT_FIELDS = new Set(["rank", "priority", "updated_at", "created_at", "due", "target_on", "number", "title", "state"])

const MAX_DEPTH = 8

/** a filter's node count and depth, refused past the limits */
export function checkFilter(filter: unknown, maxNodes: number): ObjFilter {
  let nodes = 0
  const walk = (f: unknown, depth: number): ObjFilter => {
    if (++nodes > maxNodes) throw new RelayError("too_large", `a filter has at most ${maxNodes} nodes`)
    if (depth > MAX_DEPTH) throw new RelayError("invalid_params", `a filter nests at most ${MAX_DEPTH} deep`)
    if (!f || typeof f !== "object" || Array.isArray(f))
      throw new RelayError("invalid_params", "a filter is an object: {and}, {or}, {not} or {field, op, value}")
    const o = f as Record<string, unknown>
    if ("and" in o || "or" in o) {
      const list = o.and ?? o.or
      if (!Array.isArray(list)) throw new RelayError("invalid_params", "and and or take a list of filters")
      const kids = list.map((x) => walk(x, depth + 1))
      return "and" in o ? { and: kids } : { or: kids }
    }
    if ("not" in o) return { not: walk(o.not, depth + 1) }
    const field = ALIASES[String(o.field)] ?? o.field
    if (typeof field !== "string" || !OBJ_FIELDS.has(field)) throw new RelayError("invalid_params", `unknown filter field ${String(o.field)}`)
    const op = o.op ?? "eq"
    if (typeof op !== "string" || !OPS.has(op as ObjOp)) throw new RelayError("invalid_params", `unknown filter op ${String(o.op)}`)
    if ((op === "in" || op === "nin" || op === "has_any" || op === "has_all") && !Array.isArray(o.value))
      throw new RelayError("invalid_params", `${op} takes a list`)
    if (Array.isArray(o.value) && o.value.length > 500) throw new RelayError("too_large", "a filter list has at most 500 values")
    if (field === "review" || field === "reviewer") {
      const nullable = field === "reviewer" && (op === "null" || op === "not_null")
      if (!nullable && !["eq", "neq", "in", "nin"].includes(op)) throw new RelayError("invalid_params", `${field} takes no ${op}`)
      if (!nullable) {
        const values = op === "in" || op === "nin" ? (o.value as unknown[]) : [o.value]
        for (const v of values) {
          if (
            field === "review"
              ? typeof v !== "string" || !["none", "requested", "approved", "changes_requested", "dismissed"].includes(v)
              : v !== null && (typeof v !== "string" || !v.trim())
          )
            throw new RelayError("invalid_params", `invalid ${field} filter value`)
        }
      }
    }
    const cond: ObjCond = { field, op: op as ObjOp }
    if (o.value !== undefined) cond.value = o.value
    return cond
  }
  return walk(filter, 1)
}

function splitTerms(text: string): string[] {
  const out: string[] = []
  let cur = ""
  let quoted = false
  for (const ch of text) {
    if (ch === '"') {
      quoted = !quoted
      cur += ch
    } else if (/\s/.test(ch) && !quoted) {
      if (cur) out.push(cur)
      cur = ""
    } else cur += ch
  }
  if (quoted) throw new RelayError("invalid_params", "an unclosed quote in the query")
  if (cur) out.push(cur)
  return out
}

const CMP: [string, ObjOp][] = [
  ["<=", "lte"],
  [">=", "gte"],
  ["<", "lt"],
  [">", "gt"],
  ["~", "under"],
]

/** the text grammar: `field:[cmp]v1,v2`, `-field:…`, `is:flag`, `has:field`, words and "phrases"; words become search text */
export function parseObjQuery(text: string): { filter: ObjFilter | null; q: string } {
  const conds: ObjFilter[] = []
  const words: string[] = []
  for (const raw of splitTerms(text.trim())) {
    if (raw.startsWith('"')) {
      words.push(raw.replaceAll('"', ""))
      continue
    }
    const neg = raw.startsWith("-") && raw.includes(":")
    const term = neg ? raw.slice(1) : raw
    const colon = term.indexOf(":")
    const head = colon > 0 ? term.slice(0, colon).toLowerCase() : ""
    if (colon <= 0 || !(head === "is" || head === "has" || OBJ_FIELDS.has(ALIASES[head] ?? head))) {
      words.push(raw.replaceAll('"', ""))
      continue
    }
    const rest = term.slice(colon + 1)
    let cond: ObjFilter
    if (head === "is") {
      const flag = rest.toLowerCase()
      if (!FLAGS.has(flag)) throw new RelayError("invalid_params", `unknown flag is:${rest}`)
      cond =
        flag === "mine"
          ? {
              or: [
                { field: "owner", op: "eq", value: "me" },
                { field: "agent", op: "eq", value: "me" },
              ],
            }
          : { field: flag, op: "eq", value: true }
    } else if (head === "has") {
      const field = ALIASES[rest] ?? rest
      if (!OBJ_FIELDS.has(field)) throw new RelayError("invalid_params", `unknown field has:${rest}`)
      cond = { field, op: "not_null" }
    } else {
      const field = ALIASES[head] ?? head
      let op: ObjOp = "eq"
      let value = rest
      for (const [prefix, o] of CMP) {
        if (value.startsWith(prefix)) {
          op = o
          value = value.slice(prefix.length)
          break
        }
      }
      const values = value
        .split(",")
        .filter((v) => v !== "")
        .map((v) => v.replaceAll('"', ""))
      if (!values.length) throw new RelayError("invalid_params", `${head}: needs a value`)
      const typed = field === "ext_key" ? values : values.map(scalar)
      const pairs = values.filter((v) => EXTERNAL_VALUE.test(v))
      if (head === "ext" && op === "eq" && pairs.length)
        cond = {
          field: "external",
          op: "in",
          value: [...values.filter((v) => EXT_KEY.test(v)).map((v) => `key:${v}`), ...pairs],
        }
      else if (typed.length > 1) {
        const set = field === "labels" || field === "members"
        cond = op === "eq" ? { field, op: set ? "has_any" : "in", value: typed } : { or: typed.map((value) => ({ field, op, value })) }
      } else if (field === "labels" || field === "members") {
        cond = { field, op: "has", value: typed[0] }
      } else cond = { field, op, value: typed[0] }
    }
    conds.push(neg ? { not: cond } : cond)
  }
  return { filter: conds.length === 0 ? null : conds.length === 1 ? conds[0]! : { and: conds }, q: words.join(" ") }
}

function scalar(v: string): unknown {
  if (v === "true") return true
  if (v === "false") return false
  if (v === "null") return null
  if (/^-?\d+(\.\d+)?$/.test(v)) {
    const n = Number(v)
    if (!Number.isFinite(n)) throw new RelayError("invalid_params", `${v} is a number out of range`)
    return n
  }
  return v
}

const PRIORITY_NAMES: Record<string, number> = { none: 0, urgent: 1, high: 2, medium: 3, low: 4 }

/** a priority as 0..4, from a number or a name */
export function priorityOf(value: unknown): number {
  if (typeof value === "string" && Object.hasOwn(PRIORITY_NAMES, value)) return PRIORITY_NAMES[value]!
  if (typeof value === "number" && Number.isInteger(value) && value >= 0 && value <= 4) return value
  throw new RelayError("invalid_params", "priority is 0 to 4 or none, urgent, high, medium, low")
}

/** urgency order: urgent 1 first, none last */
export const prioRank = (p: number): number => (p === 0 ? 5 : p)

export const DATE = /^\d{4}-\d{2}-\d{2}$/

/** today in a time zone, as YYYY-MM-DD */
export function todayIn(tz: string, now: number): string {
  return new Intl.DateTimeFormat("en-CA", { timeZone: tz, year: "numeric", month: "2-digit", day: "2-digit" }).format(new Date(now))
}

export function addDays(date: string, days: number): string {
  const d = new Date(`${date}T00:00:00Z`)
  d.setUTCDate(d.getUTCDate() + days)
  return d.toISOString().slice(0, 10)
}

/** a date value: YYYY-MM-DD, `today`, `±<n>d` or `±<n>w` */
export function dateValue(value: unknown, tz: string, now: number): string {
  if (typeof value === "string" && DATE.test(value) && !Number.isNaN(Date.parse(`${value}T00:00:00Z`))) return value
  const today = todayIn(tz, now)
  if (value === "today") return today
  const m = typeof value === "string" ? /^([+-]?)(\d{1,4})([dw])$/.exec(value) : null
  if (m) return addDays(today, (m[1] === "-" ? -1 : 1) * Number(m[2]) * (m[3] === "w" ? 7 : 1))
  throw new RelayError("invalid_params", `${String(value)} is not a date: YYYY-MM-DD, today, ±<n>d or ±<n>w`)
}

const RFC3339 = /^(\d{4})-(\d{2})-(\d{2})[Tt](\d{2}):(\d{2}):(\d{2})(?:\.(\d+))?(?:[Zz]|([+-])(\d{2}):(\d{2}))$/

/** an RFC 3339 timestamp with its offset (`Z` or `±hh:mm`) in ms, NaN for anything else */
export function timestampMs(text: string): number {
  const m = RFC3339.exec(text)
  if (!m) return Number.NaN
  const [y, mo, d, h, mi, s] = m.slice(1, 7).map(Number) as [number, number, number, number, number, number]
  const leap = y % 4 === 0 && (y % 100 !== 0 || y % 400 === 0)
  const days = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][mo - 1]
  const oh = m[9] === undefined ? 0 : Number(m[9])
  const om = m[10] === undefined ? 0 : Number(m[10])
  if (days === undefined || d < 1 || d > days || h > 23 || mi > 59 || s > 59 || oh > 23 || om > 59) return Number.NaN
  const at = new Date(0)
  at.setUTCFullYear(y, mo - 1, d)
  at.setUTCHours(h, mi, s, Number((m[7] ?? "").padEnd(3, "0").slice(0, 3)))
  return at.getTime() - (m[8] === "-" ? -1 : 1) * (oh * 60 + om) * 60_000
}

/** a timestamp value in ms: RFC 3339 with an offset, or `-<n>h` / `-<n>d` / `-<n>w` before now */
export function timeValue(value: unknown, now: number): number {
  const m = typeof value === "string" ? /^-(\d{1,5})([hdw])$/.exec(value) : null
  if (m) return now - Number(m[1]) * (m[2] === "h" ? 3_600_000 : m[2] === "d" ? 86_400_000 : 604_800_000)
  const t = typeof value === "string" ? timestampMs(value) : Number.NaN
  if (Number.isNaN(t)) throw new RelayError("invalid_params", `${String(value)} is not a time: RFC 3339 with an offset, or -<n>h, -<n>d, -<n>w`)
  return t
}

export function checkSort(sort: unknown): ObjSort[] {
  if (sort === undefined || sort === null) return []
  if (!Array.isArray(sort) || sort.length > 3) throw new RelayError("invalid_params", "sort is a list of at most 3 {field, dir}")
  const seen = new Set<string>()
  return sort.map((s) => {
    const field = (s as { field?: unknown })?.field
    const dir = (s as { dir?: unknown })?.dir ?? "asc"
    if (typeof field !== "string" || !SORT_FIELDS.has(field)) throw new RelayError("invalid_params", `cannot sort by ${String(field)}`)
    if (dir !== "asc" && dir !== "desc") throw new RelayError("invalid_params", "dir is asc or desc")
    if (seen.has(field)) throw new RelayError("invalid_params", `sort names ${field} twice`)
    seen.add(field)
    return { field, dir }
  })
}

const WORD = /[\p{L}\p{N}]{2,}/gu

/** the first `n` UTF-16 code units of `s`, one fewer where the cut would split a surrogate pair */
export function cut(s: string, n: number): string {
  const code = s.charCodeAt(n)
  return code >= 0xdc00 && code <= 0xdfff && n > 0 ? s.slice(0, n - 1) : s.slice(0, n)
}

/** a text's search terms: lowercased word runs of at least 2 characters, deduplicated */
export function termsOf(text: string): string[] {
  const out = new Set<string>()
  for (const m of text.toLowerCase().normalize("NFKC").matchAll(WORD)) {
    out.add(cut(m[0], 64))
  }
  return [...out]
}

/** a query's search tokens, at most 16 */
export function queryTokens(q: string): string[] {
  return termsOf(q).slice(0, 16)
}

/** the upper bound of a prefix range */
export const prefixEnd = (prefix: string): string => `${prefix}\u{10ffff}`

export function encodeCursor(values: unknown[]): string {
  const bytes = new TextEncoder().encode(JSON.stringify(values))
  let bin = ""
  for (const b of bytes) bin += String.fromCharCode(b)
  return btoa(bin).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "")
}

export function decodeCursor(cursor: unknown, length: number): unknown[] {
  try {
    if (typeof cursor !== "string" || cursor.length > 4096) throw new Error()
    const bin = atob(cursor.replaceAll("-", "+").replaceAll("_", "/"))
    const values = JSON.parse(new TextDecoder().decode(Uint8Array.from(bin, (c) => c.charCodeAt(0)))) as unknown
    if (!Array.isArray(values) || values.length !== length) throw new Error()
    return values
  } catch {
    throw new RelayError("invalid_params", "unknown or expired cursor: list again from the start")
  }
}

const DIGITS = "0123456789abcdefghijklmnopqrstuvwxyz"

/** the next rank after `last` for an append: a base-36 increment of fixed width, so appends stay short */
export function rankAfter(last: string | null): string {
  if (last === null) return "i0000"
  const digits = [...last]
  for (let i = digits.length - 1; i >= 0; i--) {
    const d = DIGITS.indexOf(digits[i]!)
    if (d < 35) {
      digits[i] = DIGITS[d + 1]!
      return digits.join("")
    }
    digits[i] = "0"
  }
  return `${last}i`
}

/** a rank strictly between `a` and `b` (null: open end), as a base-36 fraction string */
export function rankBetween(a: string | null, b: string | null): string {
  const lo = a ?? ""
  const hi = b ?? null
  if (hi !== null && lo >= hi) throw new RelayError("invalid_params", "before and after are out of order")
  let out = ""
  for (let i = 0; i < 256; i++) {
    const l = i < lo.length ? DIGITS.indexOf(lo[i]!) : 0
    const h = hi === null ? 36 : i < hi.length ? DIGITS.indexOf(hi[i]!) : 0
    if (h - l > 1) return out + DIGITS[Math.floor((l + h) / 2)]!
    out += DIGITS[l]!
    if (hi !== null && h > l) {
      const rest = rankBetween(lo.slice(i + 1) || null, null)
      return out + rest
    }
  }
  throw new RelayError("invalid_params", "no rank fits between those items")
}
