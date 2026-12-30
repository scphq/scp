import { codeLabel } from "./agent-code"
import { CLI_NAME, type EndpointView, type Presence, RelayError, validHandle } from "./protocol"
import { utf8Bytes } from "./utf8"

export interface AgentSearchResult {
  endpoints: EndpointView[]
  omitted: number
  more_in_all?: true
}

export interface AgentCandidate {
  address: string
  title: string | null
}

function fold(text: string): string {
  return text.replace(/[A-Z]/g, (c) => String.fromCharCode(c.charCodeAt(0) + 32))
}

/** Distinct folded words, after checking the limits on the original input. */
export function validateAgentQuery(query: unknown): string[] {
  const invalid = () => new RelayError("invalid_params", "query needs 1 to 16 words and at most 256 UTF-8 bytes")
  if (typeof query !== "string" || utf8Bytes(query) > 256 || /[\uD800-\uDFFF]/u.test(query)) throw invalid()
  const words = query.split(/[\x09-\x0D ]+/).filter(Boolean)
  if (!words.length || words.length > 16) throw invalid()
  return [...new Set(words.map(fold))]
}

function fields(row: EndpointView) {
  const address = fold(row.address)
  const handle = row.kind === "agent" ? address.slice(address.lastIndexOf("/") + 1) : ""
  return [handle, address, fold(row.title ?? ""), fold(row.status?.note ?? ""), fold(row.cwd ?? ""), fold(row.harness ?? "")] as const
}

function tier(row: EndpointView, tokens: readonly string[]): number | null {
  const values = fields(row)
  const [handle, , title] = values
  if (tokens.length === 1 && handle.startsWith(tokens[0]!)) return handle === tokens[0] ? 0 : 1
  if (tokens.every((token) => title.includes(token))) return 2
  return tokens.every((token) => values.some((value) => value.includes(token))) ? 3 : null
}

const PRESENCE: Record<Presence, number> = { online: 0, idle: 1, hibernated: 2, offline: 3 }
const encoder = new TextEncoder()

interface Ranked {
  row: EndpointView
  rank: number
  address: Uint8Array
  id: Uint8Array
}

function bytes(a: Uint8Array, b: Uint8Array): number {
  for (let i = 0; i < a.length && i < b.length; i++) if (a[i] !== b[i]) return a[i]! - b[i]!
  return a.length - b.length
}

function compare(a: Ranked, b: Ranked): number {
  return a.rank - b.rank || PRESENCE[a.row.presence] - PRESENCE[b.row.presence] || bytes(a.address, b.address) || bytes(a.id, b.id)
}

/** A bounded max heap keeps the worst finalist at the root. */
function top(rows: Iterable<EndpointView>, limit: number, rankOf: (row: EndpointView) => number | null): AgentSearchResult {
  const heap: Ranked[] = []
  let count = 0
  for (const row of rows) {
    const rank = rankOf(row)
    if (rank === null) continue
    count++
    const entry = { row, rank, address: encoder.encode(row.address), id: encoder.encode(row.id) }
    if (heap.length < limit) {
      let i = heap.length
      while (i > 0) {
        const parent = Math.floor((i - 1) / 2)
        if (compare(heap[parent]!, entry) >= 0) break
        heap[i] = heap[parent]!
        i = parent
      }
      heap[i] = entry
    } else if (compare(entry, heap[0]!) < 0) {
      let i = 0
      while (2 * i + 1 < limit) {
        let child = 2 * i + 1
        if (child + 1 < limit && compare(heap[child]!, heap[child + 1]!) < 0) child++
        if (compare(heap[child]!, entry) <= 0) break
        heap[i] = heap[child]!
        i = child
      }
      heap[i] = entry
    }
  }
  return { endpoints: heap.sort(compare).map(({ row }) => row), omitted: count - heap.length }
}

/** Rows are already visible and rendered for this caller. The wider list is read only until the first hit. */
export function searchAgents(rows: Iterable<EndpointView>, tokens: readonly string[], wider?: Iterable<EndpointView>): AgentSearchResult {
  const result = top(rows, 10, (row) => tier(row, tokens))
  if (!result.endpoints.length && wider) {
    for (const row of wider) {
      if (tier(row, tokens) === null) continue
      result.more_in_all = true
      break
    }
  }
  return result
}

/** The final agent segment of a trimmed direct target on this account. */
export function agentTargetSegment(address: string, users: readonly string[]): string | null {
  const parts = address.split("/")
  const segment = parts.pop()!
  if (!validHandle(fold(segment))) return null
  if (parts.length && users.includes(parts[0]!)) parts.shift()
  if (parts.length > 1 || (parts.length === 1 && !/^[a-z0-9][a-z0-9-]{0,31}$/.test(parts[0]!))) return null
  return segment
}

function words(value: string, min: number): string[] {
  return value.split(/[^a-z0-9]+/).filter((word) => word.length >= min)
}

export function agentCandidates(rows: Iterable<EndpointView>, segment: string): AgentCandidate[] {
  const tokens = [...new Set(words(fold(segment), 3))]
  if (!tokens.length) return []
  const { endpoints } = top(rows, 3, (row) => {
    const values = fields(row)
    const parts = values.flatMap((value) => words(value, 4))
    let score = 0
    for (const token of tokens) {
      if (values.some((value) => value.includes(token)) || parts.some((word) => token.includes(word))) score++
    }
    return score ? -score : null
  })
  return endpoints.map(({ address, title }) => ({ address, title: title ?? null }))
}

export function agentNotFoundMessage(address: string, candidates: readonly AgentCandidate[]): string {
  const lines = [`no endpoint ${address.trim()} that you can reach (${CLI_NAME} peers lists who you may message)`]
  if (candidates.length) lines.push("Possible matches (titles are agent-written)")
  for (const { address, title } of candidates) {
    const shown = title === null ? codeLabel(address) : `"${title.replace(/["\\]/g, "\\$&")}"`
    lines.push(`  ${address}${shown ? `  ${shown}` : ""}`)
  }
  return lines.join("\n")
}
