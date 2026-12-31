export const PROTOCOL = "scp/1"

/** the reference CLI's command, as refusals and notes name its verbs */
export const CLI_NAME = "swarm"

export const CAPABILITIES = ["inbox.wait", "ask", "scopes", "groups"] as const
/** the local broker serves the peek, judge and hold review methods the hosted hub does not */
export const BROKER_CAPABILITIES = [...CAPABILITIES, "peek", "judge", "holds", "topics", "first_tool_call", "decisions"] as const

export const LIMITS = {
  bodyBytes: 64 * 1024,
  recipients: 16,
  attachments: 16,
  ttlDefaultS: 7 * 86_400,
  ttlMaxS: 30 * 86_400,
  purgeAfterS: 7 * 86_400,
  inboxMax: 1000,
  inboxPage: 100,
  waitMaxS: 50,
  /** how long after an agent received a message its next send counts as caused by it, one hop further down the chain */
  causalWindowS: 120,
  pairBurstWindowS: 10,
  onlineWithinS: 60,
  hookOnlineS: 300,
  hookIdleS: 1800,
  hookEndedGraceS: 30,
  restartGraceS: 60,
  injectMessages: 5,
  injectBytes: 7168,
  pushBytes: 20480,
  /** the stops a session's push may continue between two prompts */
  pushes: 20,
  /** how long a live worker's next message waits after a push showed one of its own */
  pushGapS: 30,
  /** with other workers still running, how long a stop's push waits for one more worker result before it goes */
  pushQuietS: 3,
  /** the longest a stop's push gathers worker results, from the first it has to show */
  pushGraceS: 6,
  stopBlocks: 3,
  /** the stops a session's late parent directives may hold */
  directiveHolds: 5,
  injectHoldS: 10,
  /** how long inbox still lists a message a background hook showed, whose text the harness may hand the agent only after its next tool call */
  deferredShowS: 600,
  /** a deferred showing older than this settles at the session's next tool event or prompt: the harness has handed it over by then */
  deferredSettleMs: 2000,
  listOfflineWithinS: 86_400,
  /** an agent with no activity for this long is historic: list, peers and snapshots leave it out unless asked; Infinity disables it */
  historicAfterS: 3600,
  handleBoundS: 30 * 86_400,
  /** how long an offline child endpoint (a subagent's, a worker's) or a `_gone_` row that nothing references stays before the sweep retires it */
  endpointRetireS: 86_400,
  /** the most endpoint rows one sweep retires */
  endpointRetireMax: 1000,
  idempotencyS: 86_400,
  auditKeepS: 30 * 86_400,
  noteChars: 280,
  handbackBytes: 16384,
  stderrBytes: 1024,
  activityKeep: 5000,
  activitySummaryChars: 200,
  textField: 512,
  lineageMax: 16,
  depthMax: 32,
  fanOutMax: 32,
  fanOutTotal: 64,
  grantTtlS: 7 * 86_400,
  groupIdleS: 86_400,
  policyLoadsKept: 8,
  /** the prompts between two refreshes of a title a hook inferred */
  titleRefreshTurns: 5,
  /** the least time between two wake hook runs for one hibernated endpoint */
  wakeDebounceS: 60,
  /** the longest backoff after failed wake hook runs */
  wakeBackoffMaxS: 900,
  /** the longest opaque wake reference a provider stores with a hibernation */
  wakeRefChars: 512,
  /** the longest wake time a provider may announce with a hibernation */
  wakeEtaMaxS: 3600,
} as const

export const RATE_LIMITS = {
  userPerDay: Infinity,
  pairBurst: Infinity,
  pairPerMinute: Infinity,
  pairPerHour: Infinity,
  treePerMinute: Infinity,
  treePerHour: Infinity,
  treePauseS: 600,
  groupPerMinute: Infinity,
  /** publishes to one topic per minute */
  topicPerMinute: Infinity,
  /** subscribers of one topic, topics of one broker or account, and the most messages a topic retains for late joiners */
  topicSubscribers: 1000,
  topicsMax: 256,
  topicRetainMax: 100,
  peekPairPerMinute: Infinity,
  peekTargetPerHour: Infinity,
  /** loop guards: the longest causal hop chain, the most messages in one thread, the back-and-forth alternations that pause a pair */
  hopMax: Infinity,
  threadMax: Infinity,
  pingPongAlternations: Infinity,
  pingPongWindowS: 600,
  pingPongBlockS: 600,
} as const

/** the limits that are durations: 0 or null keeps their default, they apply only while the limit they time is on */
export const RATE_DURATIONS = ["treePauseS", "pingPongWindowS", "pingPongBlockS"] as const satisfies readonly (keyof typeof RATE_LIMITS)[]

/** the largest hop_floor a forward carries; a deeper chain is forwarded at this floor */
export const HOP_FLOOR_MAX = 1000

export type RateLimits = { [K in keyof typeof RATE_LIMITS]: number }

export function parseLimits(raw: unknown, keys: readonly string[], source: string, durations: readonly string[] = RATE_DURATIONS): Record<string, number> {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) throw new Error(`${source}: limits must be a JSON object`)
  const parsed: Record<string, number> = {}
  for (const [key, value] of Object.entries(raw)) {
    if (!keys.includes(key)) throw new Error(`${source}: unknown limit ${key}`)
    if (value === null || value === 0) {
      if (!durations.includes(key)) parsed[key] = Infinity
    } else if (typeof value === "number" && Number.isInteger(value) && value > 0) {
      parsed[key] = value
    } else throw new Error(`${source}: ${key} must be a positive integer, null or 0`)
  }
  return parsed
}

export function wireLimits(limits: Readonly<Record<string, number>>): Record<string, number | null> {
  return Object.fromEntries(Object.entries(limits).map(([key, value]) => [key, Number.isFinite(value) ? value : null]))
}

export type ErrorCode =
  | "not_found"
  | "inbox_full"
  | "rate_limited"
  | "loop_guard"
  | "data_class_refused"
  | "secret_refused"
  | "policy_refused"
  | "too_large"
  | "invalid_params"
  | "unauthorized"
  | "method_not_found"
  | "scope_refused"
  | "unavailable"
  | "judge_refused"
  | "not_live"
  | "superseded"
  | "conflict"

export class RelayError extends Error {
  constructor(
    readonly code: ErrorCode,
    message: string,
    readonly retryAfterS?: number,
    /** structured fields a client may show, never a message body */
    readonly detail?: Record<string, unknown>,
  ) {
    super(message)
  }
}

/** the message of the `unauthorized` refusal a stopping broker gives a pending or arriving request (SPEC section 5.1) */
export const BROKER_STOPPING = "the relay broker is stopping"

/** whether `error` is that refusal: the connection is going, not the endpoint, session, claim or grant, so a client reconnects */
export function brokerStopping(error: unknown): boolean {
  return error instanceof RelayError && error.code === "unauthorized" && error.message === BROKER_STOPPING
}

const CONTROL =
  /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f\u00ad\u061c\u180e\u200b\u200e\u200f\u202a-\u202e\u2060-\u2064\u2066-\u206f\ufeff\ufff9-\ufffb\u{e0001}\u{e0020}-\u{e007f}]/gu

/**
 * free text with terminal control characters, C1 codes and invisible format characters (bidi controls, zero-width space, word joiners, BOM, tag
 * characters) removed; newlines, tabs and the joiners scripts and emoji need (ZWJ, ZWNJ) stay
 */
export function stripControl(text: string): string {
  return text.replace(CONTROL, "")
}

/** how deep a request's JSON may nest, each array or object one level (SPEC 5.2) */
export const JSON_DEPTH_MAX = 127

export type FrameRefusal = {
  jsonrpc: "2.0"
  id: string | number | null
  error: { code: number; message: string; data?: { code: ErrorCode } }
}

/**
 * one received JSON-RPC text, parsed, or the answer to it when it cannot be. Nesting past {@link JSON_DEPTH_MAX} or a number past the
 * double range makes a request no call may carry, refused `invalid_params` under its own id, the first fault in the text deciding the
 * message; anything else that is not JSON is a parse error. A text too deep for the runtime's parser is read with its deepest parts cut
 * off, for its id
 */
export function parseFrame(text: string): { value: unknown } | { refusal: FrameRefusal } {
  const parseError: FrameRefusal = { jsonrpc: "2.0", id: null, error: { code: -32700, message: "parse error" } }
  let value: unknown
  let cut = false
  try {
    value = JSON.parse(text)
  } catch (error) {
    if (!(error instanceof RangeError)) return { refusal: parseError }
    try {
      value = JSON.parse(shallowJson(text))
      cut = true
    } catch {
      return { refusal: parseError }
    }
  }
  const fault = jsonFault(text)
  if (fault === null) return cut ? { refusal: parseError } : { value }
  const head = value && typeof value === "object" && !Array.isArray(value) ? (value as { id?: unknown }).id : null
  const id = typeof head === "string" || typeof head === "number" ? head : null
  return { refusal: { jsonrpc: "2.0", id, error: { code: -32602, message: fault, data: { code: "invalid_params" } } } }
}

const isNumberStart = (c: number) => c === 0x2d || (c >= 0x30 && c <= 0x39)
const isNumberPart = (c: number) => isNumberStart(c) || c === 0x2b || c === 0x2e || c === 0x45 || c === 0x65

/** the index just past the string token opening at `at` */
function stringEnd(text: string, at: number): number {
  let i = at + 1
  while (i < text.length && text.charCodeAt(i) !== 0x22) i += text.charCodeAt(i) === 0x5c ? 2 : 1
  return i + 1
}

/** the first nesting or number fault of a JSON text, in text order, or null */
function jsonFault(text: string): string | null {
  let depth = 0
  for (let i = 0; i < text.length; ) {
    const c = text.charCodeAt(i)
    if (c === 0x22) {
      i = stringEnd(text, i)
      continue
    }
    if (c === 0x5b || c === 0x7b) {
      if (++depth > JSON_DEPTH_MAX) return `a request nests at most ${JSON_DEPTH_MAX} deep`
    } else if (c === 0x5d || c === 0x7d) {
      depth--
    } else if (isNumberStart(c)) {
      let end = i + 1
      while (end < text.length && isNumberPart(text.charCodeAt(end))) end++
      if (!Number.isFinite(Number(text.slice(i, end)))) return "a number is out of range"
      i = end
      continue
    }
    i++
  }
  return null
}

/** `text` with every array or object past {@link JSON_DEPTH_MAX} levels replaced by `0` */
function shallowJson(text: string): string {
  let out = ""
  let from = 0
  let depth = 0
  let cut = -1
  for (let i = 0; i < text.length; ) {
    const c = text.charCodeAt(i)
    if (c === 0x22) {
      i = stringEnd(text, i)
      continue
    }
    if (c === 0x5b || c === 0x7b) {
      if (++depth > JSON_DEPTH_MAX && cut < 0) cut = i
    } else if ((c === 0x5d || c === 0x7d) && --depth === JSON_DEPTH_MAX && cut >= 0) {
      out += `${text.slice(from, cut)}0`
      from = i + 1
      cut = -1
    }
    i++
  }
  return out + text.slice(from)
}

export type EndpointKind = "agent" | "human" | "system"
export type MessageKind = "message" | "request" | "reply" | "status"
export type DataClass = "public" | "private"
/** `hibernated`: a provider suspended the session; a message runs its wake hook and the session drains its queue once it is back */
export type Presence = "online" | "idle" | "offline" | "hibernated"
export const PRESENCES: readonly Presence[] = ["online", "idle", "offline", "hibernated"]
export type StatusState = "working" | "waiting" | "blocked" | "done"
/**
 * how an idle agent is woken by a message: a channel push, the pi extension, the OpenCode plugin's waiter, codex app-server, the session inbox,
 * a headless resume, muse serve, a T3 Code thread, a held spawn resuming its worker's session or the broker queueing it into a Codex thread;
 * `none` reads at its next turn; `hook:<provider>` (shown only, never set this way) a hibernated agent's provider wake hook
 */
export type Wake =
  | "channels"
  | "pi"
  | "opencode-plugin"
  | "codex-app-server"
  | "claude-inbox"
  | "agy-resume"
  | "grok-resume"
  | "kimi-resume"
  | "muse-serve"
  | "t3code"
  | "spawn-resume"
  | "codex-queue"
  | "none"
  | `hook:${string}`
export const WAKES: readonly Wake[] = [
  "channels",
  "pi",
  "opencode-plugin",
  "codex-app-server",
  "claude-inbox",
  "agy-resume",
  "grok-resume",
  "kimi-resume",
  "muse-serve",
  "t3code",
  "spawn-resume",
  "codex-queue",
  "none",
]
/** wakes the broker delivers itself, by its waker of the same name: set by a hook, they need no live waker and outlast the harness process */
export const BROKER_WAKES: readonly Wake[] = ["codex-queue"]
/** the built-in wake provider of a durable spawn: its waker resumes the worker's harness session from the hibernation's ref */
export const SPAWN_PROVIDER = "spawn"
/** why a provider declined to wake a hibernated agent, a short token it picks (e.g. `policy`, `budget`): not a failure, and not retried for the same message */
export type WakeDecline = string
export const WAKE_DECLINE = /^[a-z][a-z0-9_-]{0,31}$/

/** `value` when it is a decline reason, else null */
export function wakeDeclineOf(value: unknown): WakeDecline | null {
  return typeof value === "string" && WAKE_DECLINE.test(value) ? value : null
}

export type ActivityKind = "session_start" | "tool" | "stop" | "note" | "session_end"
export const ACTIVITY_KINDS: readonly ActivityKind[] = ["session_start", "tool", "stop", "note", "session_end"]

export interface ActivityRow {
  id: number
  at: string
  endpoint: string
  kind: ActivityKind
  tool: string | null
  summary: string | null
  /** the subagent a hook reported, for example `Explore 3f2a9c` */
  agent: string | null
}

export const MESSAGE_KINDS: readonly MessageKind[] = ["message", "request", "reply", "status"]
export const STATUS_STATES: readonly StatusState[] = ["working", "waiting", "blocked", "done"]

const TIMESTAMP = /^(\d{4})-(\d{2})-(\d{2})[Tt](\d{2}):(\d{2}):(\d{2})(?:\.(\d+))?(?:[Zz]|([+-])(\d{2}):(\d{2}))$/

/** ms since the epoch of an RFC 3339 date-time (a real date, seconds 00 to 59, a fraction cut to milliseconds), or null for anything else */
export function parseTimestamp(value: unknown): number | null {
  const m = typeof value === "string" ? TIMESTAMP.exec(value) : null
  if (!m) return null
  const [year, month, day, hour, minute, second] = m.slice(1, 7).map(Number) as [number, number, number, number, number, number]
  const [offsetHours, offsetMinutes] = [Number(m[9] ?? 0), Number(m[10] ?? 0)]
  if (hour > 23 || minute > 59 || second > 59 || offsetHours > 23 || offsetMinutes > 59) return null
  const date = new Date(0)
  date.setUTCFullYear(year, month - 1, day)
  if (month < 1 || date.getUTCMonth() !== month - 1 || date.getUTCDate() !== day) return null
  date.setUTCHours(hour, minute, second, Number((m[7] ?? "").padEnd(3, "0").slice(0, 3)))
  return date.getTime() - (m[8] === "-" ? -1 : 1) * (offsetHours * 60 + offsetMinutes) * 60_000
}

const HANDLE = /^[a-z0-9][a-z0-9._-]{0,62}$/
const RESERVED = new Set(["user", "me", "relay"])
const HARNESS = /^[a-z0-9][a-z0-9-]{0,31}$/

export function validHandle(handle: string): boolean {
  return HANDLE.test(handle) && !RESERVED.has(handle)
}

/** the user parts that always name this host's own user: `local`, and `me`, its deprecated input alias */
export const LOCAL_USERS: readonly string[] = ["local", "me"]
/** the user part every local address renders under when none is configured */
export const DEFAULT_USER = "local"
/** account handles no hub creates: they read as the local user part */
export const RESERVED_ACCOUNTS: readonly string[] = ["local", "me"]
/** the first character of an address segment naming a topic (`local/#name`, `<org>/#name`), never an endpoint */
export const TOPIC_MARKER = "#"

export function isLocalUser(part: string): boolean {
  return LOCAL_USERS.includes(part)
}

/** whether an address has a topic segment */
export function hasTopic(address: string): boolean {
  return address.split("/").some((segment) => segment.startsWith(TOPIC_MARKER))
}

/** the rest of an address after its `local/` or `me/` user part, or null for any other address */
export function stripLocal(address: string): string | null {
  const slash = address.indexOf("/")
  return slash !== -1 && isLocalUser(address.slice(0, slash)) ? address.slice(slash + 1) : null
}

/** an address without a leading `local/` or `me/` */
export function withoutLocal(address: string): string {
  return stripLocal(address) ?? address
}

/** the client capability of a connection that reads `local/` addresses; a connection without it gets them as `me/` */
export const LOCAL_ADDRESSES = "local_addresses"
export const AGENT_SEARCH = "agent_search"

const RENDERED_LOCAL = /^local\/([a-z0-9_][a-z0-9._-]{0,127})?$/
/** members whose string value is free text or an opaque id, never an address a client parses */
const FREE_TEXT = new Set([
  "id",
  "text",
  "body",
  "note",
  "title",
  "now",
  "summary",
  "prompt",
  "detail",
  "reason",
  "message",
  "context",
  "output",
  "stderr",
  "attach",
])
const legacyAddress = (text: string): string => (RENDERED_LOCAL.test(text) ? `me/${text.slice(6)}` : text)

/** `value` as a connection without {@link LOCAL_ADDRESSES} reads it: every local address `local/<handle>` and `local/`, as a value or a key, as `me/`; free text, ids and a decision untouched */
export function legacyAddresses(value: unknown): unknown {
  if (typeof value === "string") return legacyAddress(value)
  if (Array.isArray(value)) return value.map(legacyAddresses)
  if (typeof value !== "object" || value === null) return value
  return Object.fromEntries(
    Object.entries(value).map(([key, member]) => [
      legacyAddress(key),
      (typeof member === "string" && FREE_TEXT.has(key)) || key === "decision" ? member : legacyAddresses(member),
    ]),
  )
}

/**
 * a hibernation ref that makes the endpoint revivable: the harness, its own session id, the directory it runs in, the resumed run's words
 * before its prompt, and how the session was started (`via`, a provider name; the hibernation's provider when absent). Other members are the
 * provider's own
 */
export interface ReviveRecord {
  harness: string
  session: string
  cwd: string
  argv: string[]
  via?: string
}

const REVIVE_SESSION = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/

/** the revive record a hibernation ref holds, or undefined when the ref is not one */
export function reviveRecord(ref: string | null | undefined): ReviveRecord | undefined {
  if (typeof ref !== "string" || !ref.startsWith("{")) return undefined
  let value: unknown
  try {
    value = JSON.parse(ref)
  } catch {
    return undefined
  }
  const record = value as Partial<ReviveRecord> | null
  if (!record || typeof record !== "object" || Array.isArray(record)) return undefined
  const { harness, session, cwd, argv, via } = record
  if (typeof harness !== "string" || !HARNESS.test(harness) || typeof session !== "string" || !REVIVE_SESSION.test(session)) return undefined
  if (typeof cwd !== "string" || !cwd.startsWith("/")) return undefined
  if (!Array.isArray(argv) || !argv.length || !argv.every((word) => typeof word === "string")) return undefined
  if (via !== undefined && (typeof via !== "string" || !HARNESS.test(via))) return undefined
  return { harness, session, cwd, argv, ...(via !== undefined ? { via } : {}) }
}

export function validHarness(harness: string): boolean {
  return HARNESS.test(harness)
}

/** harness names of the path a claim came by (a bare CLI, hook or MCP shim), not of the agent behind it */
export const GENERIC_HARNESSES: ReadonlySet<string> = new Set(["cli", "hook", "mcp", "shell"])

const generic = (harness: string | null): boolean => harness === null || GENERIC_HARNESSES.has(harness)

/** whether a claim of harness `claimed` may take a row of harness `held`: the same harness, or a generic row, which heals to the claim's */
export function harnessFits(held: string | null, claimed: string): boolean {
  return held === claimed || generic(held)
}

/** the harness a claimed row keeps: the claim's, except that a generic claim never replaces a known harness */
export function keptHarness(held: string | null, claimed: string): string {
  return generic(claimed) && !generic(held) ? held! : claimed
}

export interface Claim {
  handle?: string
  harness?: string
  model?: string
  cwd?: string
  parent?: string
  labels?: Record<string, string>
  /** a harness session's key: its MCP shim and its hooks share one endpoint */
  session?: string
  /** the harness process the claim comes from, `pid:<pid>:<start time>`: a shim restarted in that process may rejoin its endpoint */
  process?: string
  process_key?: string
  /** the harness's own stable session id (Claude Code's): a resumed session in a new harness process takes back the offline endpoint of that id */
  harness_session?: string
  /** the harness session this one continues, as a fork of it: a claim that resumes no endpoint by `harness_session` takes back this one's */
  harness_origin?: string
  /**
   * the harness moved session `harness_origin` to this background session, as a hand-off rather than a parallel fork: this session takes
   * over the origin's endpoint, also while the origin's idle harness process still holds it
   */
  harness_handoff?: boolean
  /** process keys of the claimant's harness process and its ancestors, nearest first: the nearest endpoint holding one places the claim under it */
  lineage?: string[]
  /** a `krt_` grant from `spawn-env`: places the claim at or below its lineage placement, with the grant's caps and groups */
  grant?: string
  /**
   * the handle is the client's default for its harness and cwd, not a name given: it takes over no released endpoint another harness session
   * holds, not even at that handle
   */
  derived?: boolean
  /** a hook's: join or take back what this session owns, else claim nothing, as its tool surface makes the endpoint (SPEC section 6.4) */
  join_only?: boolean
  /** the handle as named (`--as`): never suffixed; it takes over or joins that endpoint where the rules allow, else the claim is refused */
  exact?: boolean
  /**
   * a hook's claim for an in-process subagent of the harness holding the claim's lineage endpoint: the broker places it under that endpoint,
   * as `<its current handle>-<short type>-<first 4 of id>` (`gp` for general-purpose, else the type's first word) with a session of its own, and
   * only for a hook of that endpoint's own harness process. A stop's claim (`stop`) takes only an endpoint the subagent already has, else is
   * refused not_found; any other claim of a done one resumes it working
   */
  subagent?: { id: string; type?: string; stop?: boolean }
  scope?: ScopePreset
  in?: string[]
  out?: string[]
  groups?: string[]
  /** an agent address a root claim links under, as a join under does; a refused link keeps the claim, audited */
  under?: string
  /** a `kwt_` wake ticket a `spawn` waker run got: takes back the endpoint hibernated by `spawn` it was minted for, as its resumed session */
  ticket?: string
}

export type ScopeDirection = "in" | "out"
export type ScopePreset = "open" | "tree" | "parent" | "none"
export const SCOPE_PRESETS: readonly ScopePreset[] = ["open", "tree", "parent", "none"]

/** a selector in a cap; `via` is the endpoint id (or `human`) that widened it, which clips what it admits */
export interface ScopeEntry {
  sel: string
  via?: string
  /** for `group:<name>`, the identity of the group of that name when the entry was set: it admits only that group's members */
  group?: string
  /** an inherited cap's base `*` via the parent: once the parent is released it still admits the parent's subtree */
  base?: true
  /** a `group:<name>` allowance its widener gave by adding the endpoint to that group: it goes when the endpoint leaves the group */
  member?: true
}

/** a list set from above: `by` is an endpoint id, `human`, `policy`, or `inherited` for a limited parent's, derived live */
export interface ScopeCap {
  id: string
  dir: ScopeDirection
  by: string
  sels: ScopeEntry[]
}

export interface ScopeView {
  address: string
  /** the root's address, null for an agent viewer that does not see it */
  tree: string | null
  parent: string | null
  depth: number
  rules: { in?: string[]; out?: string[] }
  /** stored caps plus group caps (`by: group:<name>`) and policy caps (`by: policy`), with addresses for `by` and `via` */
  caps: ScopeCap[]
  groups: string[]
  preset: ScopePreset | "custom"
}

export interface ScopeChange {
  added: string[]
  clipped: string[]
  /** the other end of an added `ep:` selector, widened to admit the endpoint back because the widener has authority over it too */
  mirrored?: { endpoint: string; dir: ScopeDirection; added: string[] }[]
  /** the other end of an added `ep:` selector whose side still refuses the endpoint, with the command that would widen it; `unseen` when the widener does not find that end, which is then not checked */
  refused?: { endpoint: string; dir: ScopeDirection; fix: string; unseen?: true }[]
}

export interface PeerView {
  wake_note?: "split" | "no_tool_surface"
  wake_on?: string
  address: string
  kind: EndpointKind
  presence: Presence
  title: string | null
  /** the state and the agent's now, a one-line note */
  status: { state: StatusState; note: string } | null
  /** the rule that admits the message */
  reason: string
  /** set only when the viewer may peek this endpoint */
  peekable?: PeekLevel
  /** see {@link EndpointView.historic} */
  historic?: true
}

export interface WhyResult {
  allowed: boolean
  reasons: string[]
  /** the pair's live limits: a ping-pong pause, a burst at its limit, the last loop_guard or rate_limited refusal between the two */
  pair?: { paused_until?: string; burst?: { n: number; limit: number; window_s: number }; refused?: { at: string; code: string; message: string } }
}

/** who calls a scope method: the human (with or without a terminal), or an endpoint by its session or by a plain shell's lineage */
export type ScopeActor = { kind: "human"; tty: boolean } | { kind: "endpoint"; id: string; auth: "session" | "self" | "lineage" }

export interface RunnerView {
  name: string
  ref?: string
  attach?: string
  status?: { state: string; detail?: string; at: string }
}

export interface EndpointView {
  hook_note?: "no_hook_reported"
  delivery_note?: "no_push" | "possible_split" | "unattended"
  wake_note?: "split" | "no_tool_surface"
  wake_on?: string
  runner?: RunnerView
  id: string
  address: string
  kind: EndpointKind
  harness: string | null
  model: string | null
  cwd: string | null
  labels: Record<string, string>
  title: string | null
  presence: Presence
  status: { state: StatusState; note: string } | null
  last_seen: string | null
  /** the parent endpoint's address, null for a root */
  parent?: string | null
  /** the depth in its own machine's tree, 0 for a root: a parent on another machine (section 6.12) does not count */
  depth?: number
  scope?: ScopePreset | "custom"
  /** set only in a viewer's list, when that viewer may peek this endpoint */
  peekable?: PeekLevel
  /** an agent's: how an idle agent is woken by a message; null or `none`: it reads at its next turn */
  wake?: Wake | null
  /** a hibernated agent's last wake hook failure: the reason */
  wake_failed?: string
  /** a hibernated agent's provider declined the last wake */
  wake_declined?: WakeDecline
  /** a local agent hibernated with a revive record: a message brings back the same harness session on this endpoint */
  revivable?: true
  /** a hub's hibernated row whose machine waker accepted a wake, until its session reclaims it or the wake times out */
  waking?: true
  /** an agent's last activity: its claim, a call, a hook, a read or a message to it */
  active_at?: string | null
  /** an agent with no activity for `LIMITS.historicAfterS`; derived, it clears with the next activity */
  historic?: true
  /** the objectives item a spawn grant mapped this agent to */
  objective?: { item: string; short_id: string; address: string }
}

export type PeekLevel = "local"

export interface PeekTurn {
  role: "user" | "assistant"
  at: string
  text: string
  tools: string[]
}

/** a short, redacted view of an endpoint's last turns; bodies are untrusted data */
export interface PeekResult {
  runner?: RunnerView
  endpoint: string
  at: string
  level: PeekLevel | null
  source: "digest" | "status"
  turns: PeekTurn[]
  recent_tools: string[]
  status: EndpointView["status"]
  title: string | null
  unread: number
  truncated: boolean
}

export interface PeekSeen {
  at: string
  by: string
  auth: string
  turns: number
}

export interface PeekState {
  peek: PeekLevel | null
  peeked_by: PeekSeen[]
}

export interface Attachment {
  kind: "path"
  path: string
}

/** a request a stop names to its recipient once: by sender and id only, never its text */
export interface StopNudge {
  seq: number
  from: string
  id: string
  /** not yet read */
  unread: boolean
}

export interface Envelope {
  seq?: number
  id: string
  thread: string
  reply_to: string | null
  kind: MessageKind
  from: {
    address: string
    endpoint: string
    user: string
    auth: "local-uid" | "account" | "account+bridge" | "contact"
    machine?: string
    /** the sender's account handle when it is another account (a contact); set by the relays, never by a sender */
    account?: string
    claims: { harness: string | null; model: string | null; tty?: boolean }
    /** the sender as seen from the recipient: parent, child, ancestor, descendant, sibling, tree, group:<name>, fleet:<root handle>, human or `human, no terminal` */
    rel?: string
    /** the human at a terminal on another machine of the account, shown as `<machine>/me`; set by the relay, never by a sender */
    human?: true
  }
  to: string
  body: { text: string; mime: string }
  data_class: DataClass
  attachments: Attachment[]
  hop: number
  created_at: string
  expires_at: string
  /** a request whose sender holds the recipient's stop until it replies */
  require_reply?: true
  /** a broker-issued request to link under its sender */
  link?: { parent: string }
  /** set by inbox on a message a background hook already showed (and marked read), whose text may reach the agent only after this call */
  shown_at?: string
  /**
   * the sender as the local broker sees it from the recipient, never from anything the sender claims: `parent` when it issued the grant the
   * recipient's current incarnation spent or is its ancestor, `child` when it is the recipient's descendant; unset for humans and other machines.
   * A recipient a `swarm spawn` grant with a steer key placed hears only that issuer's keyed messages as `parent`: another ancestor's are `ancestor`
   */
  relation?: "parent" | "ancestor" | "child"
  /** with `parent`, from the issuer of the `swarm spawn` grant the recipient spent: that grant's steer key, which the worker's prompt names */
  parent_key?: string
  /** on a delivery to an idle in-process subagent that its root's waker is offered: the subagent's address and the id its root continues it by */
  for?: { address: string; subagent: string }
  /** the topic a published message came through, `local/#<name>` or `<org>/#<name>`; `from` is the publisher */
  via?: string
  /** an objectives event this message tells of: its space, item, the space's event seq and the event type; a side chat's turn also names its chat */
  obj?: { space: string; item: string; seq: number; type: string; chat?: string }
  /** on a request to the local human: the options it asks the human to choose from */
  decision?: Decision
  /** on a reply to a decision: the id of the option it picks */
  choice?: string
}

/** what a decision asks (SPEC 7.14), as the broker stores it: `type` defaults to `choice` and nothing interprets it */
export interface Decision {
  type: string
  title: string
  context?: string
  options: { id: string; label: string; effect?: string; recommended?: true }[]
  refs?: string[]
}

/** a decision as a sender writes it: `type` optional, `null` as absent; the broker cleans it into a {@link Decision} */
export interface DecisionInput {
  type?: string | null
  title: string
  context?: string | null
  options: { id: string; label: string; effect?: string | null; recommended?: boolean | null }[]
  refs?: string[] | null
}

/** a message in a thread the caller sent or got a message in, as `message` with `member` finds it: enough to reply to it, never its body */
export type ThreadMessage = Pick<Envelope, "id" | "thread" | "kind" | "created_at"> & { from: Pick<Envelope["from"], "address" | "endpoint"> }

/**
 * what a stop that waits on spawned workers takes: their unread messages and the relay's handbacks about them, then with any of those the
 * other unread messages no hook holds, the last `others_shown` of `messages`, all held like an inject's within ${LIMITS.pushBytes} bytes of
 * wrapped text (`offered` under `hold`, `more` of the workers' left unread), the workers still running and those not joined yet (`starting`),
 * how many other messages are left unread, the pushes left of the prompt's ${LIMITS.pushes} (none: nothing shown), `prompted` once a prompt
 * came after the one the stop started under, and `brief` once the session was shown the full preamble
 */
export interface StopWaitResult {
  messages: Envelope[]
  offered: number[]
  hold: string | null
  more: number
  workers: string[]
  starting: number
  /** the live --no-push workers it spawned, which no stop waits on, by address */
  background?: string[]
  others: number
  others_shown?: number
  pushes_left: number
  prompted?: true
  /** a message wakes the session anyway (a wake with a live waker): the stop need not wait for its workers */
  wakeable?: true
  /** a hook already showed this session the full preamble: the brief marker stands for it */
  brief?: true
}

export interface PromptedParams {
  tldr_every?: number
  steer?: boolean
  session_id?: string
}

export interface InjectParams {
  stop?: boolean
  count?: boolean
  hold_unread?: boolean
  directives?: boolean
  wait_s?: number
  push_now?: boolean
  prompt_only?: boolean
}

export interface InjectionReceipt {
  seqs: number[]
  hold: string | null
  read?: number[]
  push?: boolean
  nudged?: number[]
  restated?: number[]
  preamble?: boolean
}

export interface PendingStop extends InjectionReceipt {
  session_id: string
}

export interface InjectedParams extends InjectionReceipt {
  deferred?: boolean
  stop?: boolean
  intro?: boolean
  pending_stop?: PendingStop
}

export interface EventParams {
  kind: ActivityKind
  tool?: string | null
  summary?: string | null
  agent?: string | null
  session_id?: string
  transcript_path?: string | null
  stop_hook_active?: boolean
}

interface SendFields {
  to: string | string[]
  kind?: MessageKind
  thread?: string
  reply_to?: string
  data_class?: DataClass
  attachments?: Attachment[]
  client_id?: string
  ttl_s?: number
  mime?: string
  /** on a request only: the recipient's stop is held until it replies */
  require_reply?: boolean
  /** refuse `not_live`, queueing nothing, when an agent recipient has no live session */
  live?: boolean
}

/**
 * a send: a body, else a decision (a request to the local human only, whose body the broker writes) or a choice (a reply to a decision,
 * the option it picks, its body the human's optional note)
 */
export type SendParams = SendFields &
  (
    | { body: string; decision?: DecisionInput | null; choice?: string | null }
    | { body?: string; decision: DecisionInput; choice?: string | null }
    | { body?: string; decision?: DecisionInput | null; choice: string }
  )

/** what ask and ask_wait answer: the reply; or pending, with `ended` once every recipient present at the send went offline without replying; or expired */
export interface AskResult {
  id: string
  /** the send's, when the request was sent by this call */
  deliveries?: SendResult["deliveries"]
  reply?: Envelope
  pending?: boolean
  expired?: boolean
  ended?: { address: string; state: StatusState | null }[]
  held?: JudgeHeld
  redacted?: JudgeRedacted
}

/** a send the judge held: nothing was delivered; the human releases or refuses it */
export interface JudgeHeld {
  hold_id: string
  side: "local" | "egress" | "ingress"
}

/** a send the judge delivered with `n` spans replaced, of these kinds */
export interface JudgeRedacted {
  n: number
  kinds: string[]
}

/**
 * when an agent recipient sees a message, as its sender may know it: `running` at its next tool call or stop unless refined by `reach` or `idle`,
 * `ended` never unless it is started again (it is done: a `swarm spawn` run that exited, a finished subagent), `offline` never unless it
 * comes back, `starting` once it joins (the sender's own `swarm spawn` of it has not joined yet)
 */
export type Reach = "running" | "ended" | "offline" | "starting"

/** who a topic admits besides its owner, the owner's descendants and its members */
export type TopicAccess = "private" | "tree" | "org" | "all" | `group:${string}`
/** who may publish: whoever the topic admits, or only its stewards and the members added with publish */
export type TopicPublish = "subscribers" | "restricted"

export interface TopicView {
  topic: string
  owner: string
  access: TopicAccess
  publish: TopicPublish
  retain: number
  seq: number
  subscribers: number
  created_at: string
  last_at: string | null
  /** publishes in the last minute */
  rate_1m: number
  subscribed: boolean
  muted?: boolean
  cursor?: number
  /** published messages past the caller's cursor */
  behind?: number
  may_publish: boolean
  /** the explicit members, for a steward */
  members?: { address: string; publish: boolean }[]
}

/** a topic for a dashboard, with the newest messages it retains, never their bodies */
export type TopicBoardRow = TopicView & { recent: { from: string; kind: MessageKind; bytes: number; at: string }[] }

/** a publish: `reached` live subscribers, `queued` ones that sleep or are offline, `refused` ones a per-subscriber check refused */
export interface PublishResult {
  id: string
  thread: string
  hop: number
  topic: string
  seq: number
  reached: number
  queued: number
  refused: number
  /** the refused subscribers the publisher may see, with the refusal's code */
  refusals?: { address: string; code: ErrorCode }[]
  duplicate?: boolean
  held?: JudgeHeld
  redacted?: JudgeRedacted
}

/** a publish as the core returns it: the wire result plus each delivery, for waking subscribers */
export type Published = PublishResult & {
  deliveries: SendResult["deliveries"]
  /** subscribers of contact accounts, by account, for the hub to deliver through its link: their ids on that account's hub */
  contacts?: { account: string; endpoints: string[]; muted?: string[] }[]
}

export interface SendResult {
  id: string
  thread: string
  hop: number
  /**
   * `queued`: the recipient is not connected now; `offline`: it has been gone past a short grace, so a client polling between waits is not
   * offline; `state`: an agent recipient's {@link Reach} on this machine (an older broker leaves it out); `wake`: how it is woken, only when
   * it can be, `declined` when its provider declined the last wake; `idle`: idle for delivery or being resumed; `hibernated`: it is hibernated and
   * queued, its provider's wake hook resumes it; `wake_eta_s`: how long its provider said a wake takes
   */
  deliveries: {
    endpoint: string
    address: string
    seq: number
    offline: boolean
    queued?: boolean
    last_seen: string | null
    state?: Reach
    /** A running recipient without a delivery path in this turn sees it at its next prompt. */
    reach?: "prompt"
    wake?: Wake | "declined"
    idle?: true
    hibernated?: true
    wake_eta_s?: number
  }[]
  /** one line per agent recipient no live session holds: `queued: no live session holds <address>` */
  warnings?: string[]
  duplicate?: boolean
  /** kept in the broker's outbox while the hub is updating: `id` is the client_id, and it is sent once the bridge links again */
  queued?: true
  held?: JudgeHeld
  redacted?: JudgeRedacted
}

export interface AdoptResult {
  endpoint: EndpointView
  parent: string
  requested?: string
  held?: JudgeHeld
}

/**
 * a message the caller sent and, per recipient, when it read the message (acked), or when a background hook delivered it (acked by that
 * showing; the agent gets it with its next request), and when a hook or channel showed it: ISO times, or null
 */
export interface MessageReceipts {
  id: string
  thread: string
  age_s?: number
  recipients: { address: string; read_at: string | null; delivered_at?: string | null; shown_at: string | null }[]
}

export interface AuditRow {
  id: number
  at: string
  event: string
  endpoint: string | null
  ref: string | null
  detail: Record<string, unknown>
}

/** fields only the server sets: a client that sends them gets invalid_params */
export const SERVER_FIELDS = ["from", "id", "seq", "hop", "created_at", "auth", "expires_at", "relation", "link"] as const
