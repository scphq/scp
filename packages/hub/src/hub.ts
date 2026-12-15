import { HOP_FLOOR_MAX, parseLimits, RATE_DURATIONS, RATE_LIMITS, ROLLOUT_CLOSE, type RolloutNotice, wireLimits } from "@scp-dev/core"
import { OBJ_LIMITS, type ObjCaller, type ObjLimits, type ObjOutbox, type ObjTag, parseFrame } from "@scp-dev/core"
import { MCP_PROTOCOLS, REMOTE_TOOLS, type ToolResult, ToolInputError, str as mcpString, text as mcpText, validHandle } from "@scp-dev/core"
import { remoteTool, type McpCall } from "./mcp-tools"
import {
  type ActivityRow,
  allowlisted,
  CAPABILITIES,
  CLI_NAME,
  type Claim,
  type CrossAccountLink,
  cleanText,
  dayStart,
  declaredLimits,
  type EndpointKind,
  type EndpointView,
  type Envelope,
  findSecret,
  type GateVerdict,
  gateRefusal,
  HUMAN_HANDLE,
  honestSender,
  joinRedacted,
  judgeDetailForAgents,
  type JudgePolicy,
  LIMITS,
  MESSAGE_KINDS,
  type MessageKind,
  newId,
  one,
  PREAMBLE,
  PRESENCES,
  type Presence,
  PROTOCOL,
  parseXMessage,
  RelayError,
  randomHex,
  replyGrant,
  type SendParams,
  type SendResult,
  SERVER_FIELDS,
  isTopicAddress,
  parseTopic,
  type Published,
  type PublishResult,
  type TopicBoardRow,
  type ScopeActor,
  type Sql,
  SYSTEM_HANDLE,
  sameSecret,
  untilTomorrow,
  type Wake,
  type WakeDecline,
  wakeDeclineOf,
  type XContact,
  parseXTopicDelivery,
  type XTopicCall,
  type XTopicDelivered,
  type XTopicDelivery,
  XCounters,
  type XDelivered,
  type XEnvelopeFrom,
  type XListed,
  XLIMITS,
  type XMessage,
  type XRelease,
  xlimits,
} from "@scp-dev/core"
import { endpointParts, PART_BYTES, renameGroup, PART_VIEWS, SYNC_ENDPOINTS, SYNC_PARTS, SyncTracker, syncPart } from "./parts"
import { type AccountMember, FederatedCore, MACHINE_NAME, MEMBER_ENDED, type MirrorChange, prefixRange, type RemoteView, type XEndpoint } from "./federation"
import { type Deliver, type HoldView, type JudgeClientFactory, JudgeGate, type JudgeLimits, ObjectiveHolderChanged, type Origin } from "./judge-gate"
import { countLocal, type HubStats, hubStatsSql, migrateStats } from "./stats"

export interface McpRequest {
  method: string
  session: string | null
  client: string
  body: unknown
}
export interface McpResponse {
  status: number
  headers: Record<string, string>
  body: unknown | null
}
type McpBinding = { key: string; machine: string; resume: string | null; handle: string }

export type HubAuth = "account" | "account+bridge"

export type HubRole = "owner" | "admin" | "member"

/** what the host proved about the token, plus its privilege */
export interface HubGrant {
  tokenId: string
  userId: string
  actorId: string | null
  expiresAt: number
  /** a scoped token, not a full login; a grant that doesn't say false counts as scoped */
  scoped: boolean
  /** the actor's org role; null on a personal account */
  role: HubRole | null
  /** labels set on every endpoint the token claims or mirrors, over the client's own for the same keys */
  labels?: Record<string, string>
}

/** per-socket state; JSON-serialisable, so the host can persist it with the socket */
export interface HubConn {
  id: string
  grant: HubGrant
  role: "new" | "client" | "bridge" | "observer"
  /** the machine a bridge or agent client is bound to; a human's or observer's namespace for unqualified handles */
  machine: string | null
  /** the hub endpoint id a client connection acts as */
  endpoint: string | null
  watching: boolean
  subscribed: boolean
  /** whether a human client said a terminal is attached */
  tty?: boolean
  /** a bridge that said in hello it takes endpoint lists in parts */
  parts?: boolean
  grantBinding?: string
  chatSync?: boolean
  chatSources?: boolean
}

/** a bound machine, or a revoked token's name kept as a tombstone */
export interface MachineRow {
  name: string
  kind: string
  online: boolean
  bridge: boolean
  created_at: string | null
  last_seen: string | null
  /** a machine waker URL is set; the URL and its secret are never shown */
  wake?: boolean
}

/** an endpoint as the dashboard graph draws it */
export interface GraphNode {
  address: string
  kind: EndpointKind
  harness: string | null
  title: string | null
  presence: Presence
  status: EndpointView["status"]
  last_seen: string | null
  parent: string | null
  wake?: Wake | null
  /** a hibernated agent its machine waker is waking */
  waking?: true
  /** an agent with no recent activity, drawn only when the graph is asked for historic agents */
  historic?: true
}

/** `spawn`: parent to child; `message`: sender to recipient, with the count and newest send in the graph's window */
export type GraphEdge = { kind: "spawn"; from: string; to: string } | { kind: "message"; from: string; to: string; count: number; last_at: string }

/** a machine as the graph draws it: `actor` is the member who bound it, null for the personal account's owner or a revoked name */
export interface GraphMachine extends MachineRow {
  actor: string | null
}

export interface HubGraph {
  /** the window message edges count over */
  minutes: number
  machines: GraphMachine[]
  nodes: GraphNode[]
  edges: GraphEdge[]
}

/** the default and widest window of message edges; the core keeps an hour of sender and recipient pairs */
export const GRAPH_MINUTES = 15
export const GRAPH_MINUTES_MAX = 60

/** what a read-only dashboard stream sees as it happens: addresses, kinds and presence, never a body, note, summary or label */
export type DashboardEvent =
  | { type: "presence"; at: string; machine: string | null; endpoint: string; presence: Presence; waking?: boolean }
  | { type: "message"; at: string; kind: string; from: string; to: string[]; local?: true }
  | { type: "endpoints"; at: string; machine: string }

const str = (v: unknown): string | null => (typeof v === "string" ? v : null)

/** a watcher's fleet event as a dashboard sees it, field by field; null for the kinds a dashboard does not stream */
export function dashboardEvent(event: Record<string, unknown>, at: string): DashboardEvent | null {
  if (event.type === "message") {
    const from = str(event.from)
    const to = Array.isArray(event.to) ? event.to.filter((a): a is string => typeof a === "string") : []
    if (!from || !to.length) return null
    return { type: "message", at, kind: str(event.kind) ?? "message", from, to, ...(event.local === true ? { local: true as const } : {}) }
  }
  if (event.type === "presence") {
    const endpoint = str(event.endpoint)
    const presence = (PRESENCES as readonly unknown[]).includes(event.presence) ? (event.presence as Presence) : null
    const waking = typeof event.waking === "boolean" ? { waking: event.waking } : {}
    if (presence === "hibernated" && !("waking" in waking)) return null
    return endpoint && presence ? { type: "presence", at, machine: str(event.machine), endpoint, presence, ...waking } : null
  }
  return null
}

export interface HubSocket {
  conn: HubConn
  send(text: string): void
  close(code: number, reason: string): void
}

/** what a machine waker gets: who to wake and the message's metadata, never its body */
export interface MachineWakeEvent {
  scp: 1
  event: "machine_wake"
  account: string
  machine: string
  endpoints: string[]
  message: { id: string; from: string; kind: string; thread: string; created_at: string }
  /** the sender's account handle; another account's sender never chooses the credentials a wake uses */
  from_account: string
  same_account: boolean
}

export interface HubDeps {
  sql: Sql
  /** synchronous sha256 hex */
  hash: (value: string) => string
  /** runs fn in one synchronous storage transaction, required to release holds */
  transaction?: <T>(fn: () => T) => T
  now?: () => number
  /** every live socket of this account (rebuilt from persisted state when the host restarts) */
  sockets(): HubSocket[]
  /** persist socket.conn after the hub changed it */
  save(socket: HubSocket): void
  /** structured log line, e.g. relay_action; never bodies or tokens */
  log?: (event: string, fields: Record<string, unknown>) => void
  /** live presence, endpoint and message metadata for a read-only dashboard; never a body */
  dashboard?: (event: DashboardEvent) => void
  /** overrides of {@link HUB_LIMITS}; `Infinity` disables a cap, count or byte limit, durations stay finite */
  limits?: Partial<HubLimits>
  /** the link to other accounts' relays; without it an address of another account is not found */
  crossAccount?: CrossAccountLink
  /** an HTTP client for machine waker URLs; without it (and without `machineWake`) no machine waker is called */
  fetch?: (
    url: string,
    init: { method: string; headers: Record<string, string>; body: string; signal?: AbortSignal },
  ) => Promise<{ status: number; text?: () => Promise<string> }>
  /** names this hub instance in the `rollout` notifications it sends (default a fresh id) */
  instance?: string
  /** conformance only (`SCP_TEST_HOST_WRITE_FAILS`): a change whose result holds this text fails in the hub's own write */
  hostWriteFails?: string | undefined
  /** the embedder's own machine waker, called in-process for any machine in place of a registered URL; metadata only, never a body or secret */
  machineWake?: (event: MachineWakeEvent) => Promise<{ ok: boolean; status?: number; declined?: WakeDecline }>
  /** overrides of {@link HUB_WAKE}, how and how often the machine waker is called */
  wake?: Partial<HubWakeOptions>
  /** whether the hub serves global topics (default true); without them it answers as a hub from before topics */
  topics?: boolean
  /** whether the hub serves objectives (default true); without them it answers as a hub from before objectives */
  objectives?: boolean
  /** Set false if the SQLite runtime cannot enforce review guards. */
  reviews?: boolean
  /**
   * the account's members as they stand now, read before each objectives call so that `member:<name>` and `mb_<id>` name a member who never
   * called objectives; without it objectives knows only the members it has seen
   */
  objDirectory?: () => readonly AccountMember[] | Promise<readonly AccountMember[]>
  /** optional shorter deadline for a shared directory read (at most 10 seconds) */
  objDirectoryTimeoutMs?: number
  /**
   * an objectives frame for the dashboards of members who may see it: `sees` says whether a member does, given its id and role. The frame is
   * `{type: "obj", ...}`, `{type: "obj_inbox", member, unread}` or `{type: "obj_chat", ...}`. When given, `render` produces the member's view.
   * Return false if no dashboard received the frame so a later offer can still reach one.
   */
  objDashboard?: (
    frame: Record<string, unknown>,
    sees: (member: { member: string; role: string | null }) => boolean,
    render?: (member: { member: string; role: string | null }) => Record<string, unknown>,
  ) => unknown
}

/** machine waker options; `Infinity` disables a per-hour cap or makes a decline hold until it clears */
export interface HubWakeOptions {
  /** a message from another account's contact calls the machine waker too, within the per-hour caps below */
  crossAccount: boolean
  /** machine waker calls messages from one other account may cause, an hour */
  senderAccountPerHour: number
  /** machine waker calls messages from other accounts may cause for one endpoint, an hour */
  targetPerHour: number
  /** the least time between two calls for one machine */
  debounceS: number
  /** the longest backoff after failed calls */
  backoffMaxS: number
  /** how long a row shows waking after an accepted call; its machine is not called again meanwhile */
  wakingTimeoutS: number
  /** how long a decline holds calls for its message and sender */
  declineHoldS: number
}

export const HUB_WAKE: HubWakeOptions = {
  crossAccount: false,
  senderAccountPerHour: Infinity,
  targetPerHour: Infinity,
  debounceS: LIMITS.wakeDebounceS,
  backoffMaxS: LIMITS.wakeBackoffMaxS,
  wakingTimeoutS: LIMITS.wakeDebounceS,
  declineHoldS: Number.POSITIVE_INFINITY,
}

const WAKE_DURATIONS = ["debounceS", "backoffMaxS", "wakingTimeoutS"] as const satisfies readonly (keyof HubWakeOptions)[]
const WAKE_HOUR_MS = 3_600_000

/** what a configured judge needs besides its policy */
export interface HubJudgeOptions {
  /** where the model's key_env is read */
  env: Record<string, string | undefined>
  /** the model client (default the provider's HTTP API) */
  client?: JudgeClientFactory | undefined
  /** overrides of the judge's own caps; `Infinity` disables one */
  limits?: Partial<JudgeLimits> | undefined
}

export const HUB_LIMITS = {
  ...RATE_LIMITS,
  contactPerMinute: Infinity,
  contactPerHour: Infinity,
  contactPerDay: Infinity,
  contactPerDayMax: Infinity,
  machines: Infinity,
  endpoints: Infinity,
  sockets: Infinity,
  frameBytes: 262_144,
  callsPerMinute: Infinity,
  bridgeCallsPerMinute: Infinity,
  accountCallsPerMinute: Infinity,
  acksPerMinute: Infinity,
  accountAcksPerMinute: Infinity,
  storedBytes: Infinity,
  clientMachineIdleS: 14 * 86_400,
  idlePurgeS: 30 * 86_400,
  httpWaitS: 25,
  mcpWaitS: 50,
  revalidateMs: 300_000,
  deniedS: 3600,
  refusalsPerMinute: 10,
  bridgeHandshakes: 8,
  historicAfterS: LIMITS.historicAfterS,
  ...OBJ_LIMITS,
} as const

export type HubLimits = { [K in keyof typeof HUB_LIMITS]: number }

/** `HUB_LIMITS` with the JSON object in `env.SCP_LIMITS` applied: a positive integer sets a cap, `0` or `null` lifts it */
export function hubLimits(env: { SCP_LIMITS?: string | undefined }): HubLimits {
  return { ...HUB_LIMITS, ...(env.SCP_LIMITS ? parseHubLimits(JSON.parse(env.SCP_LIMITS), "SCP_LIMITS") : {}) }
}

/** a JSON object of hub limits; a key this hub does not know is skipped with a warning, so limits shared with another relay version never stop it */
export function parseHubLimits(raw: unknown, source: string, warn: (message: string) => void = console.warn): Partial<HubLimits> {
  const known = Object.keys(HUB_LIMITS)
  const kept =
    raw && typeof raw === "object" && !Array.isArray(raw)
      ? Object.fromEntries(
          Object.entries(raw).filter(([key]) => {
            if (!known.includes(key)) warn(`${source}: ignoring unknown limit ${key}`)
            return known.includes(key)
          }),
        )
      : raw
  return parseLimits(kept, known, source, HUB_DURATIONS) as Partial<HubLimits>
}

export const HUB_DURATIONS = [
  "clientMachineIdleS",
  "idlePurgeS",
  "httpWaitS",
  "mcpWaitS",
  "revalidateMs",
  "deniedS",
  ...RATE_DURATIONS,
] as const satisfies readonly (keyof HubLimits)[]

const SWEEP_MS = 10 * 60_000
const DAY_MS = 86_400_000
const MIN_ALARM_MS = 60_000
const REVALIDATE_RETRY_MS = 30_000
const REVALIDATE_ERROR = "revalidate_error:"
const GRANT_EXPIRED = "the token grant expired, reconnect"
const DENIED = "denied:"
const TOUCH_MS = 10_000
/** how long the hub remembers an ended credential, well past the time an objectives call takes from its Worker's check to the hub */
const ENDED_CREDENTIAL_MS = 10 * 60_000
/** a bridge link still counts against `bridgeHandshakes` this long without finishing its first full mirror */
const HANDSHAKE_MS = 60_000
/** the link spread a refused bridge gets per round of `bridgeHandshakes` bridges, and its bounds */
const HANDSHAKE_JITTER_S = { perRound: 5, min: 5, max: 300 } as const

const HUB_MIGRATION = [
  `CREATE TABLE IF NOT EXISTS mcp_machines (token_id TEXT PRIMARY KEY, machine TEXT NOT NULL, created_at INTEGER NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS mcp_bindings (key TEXT PRIMARY KEY, token_id TEXT NOT NULL, machine TEXT NOT NULL, resume TEXT, handle TEXT NOT NULL, last_seen INTEGER NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS mcp_sessions (key TEXT PRIMARY KEY, token_id TEXT NOT NULL, harness TEXT NOT NULL, last_seen INTEGER NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS machines (name TEXT PRIMARY KEY, token_id TEXT NOT NULL, kind TEXT NOT NULL, created_at INTEGER NOT NULL, last_seen INTEGER)`,
  `CREATE TABLE IF NOT EXISTS hub_chat_binding (chat TEXT PRIMARY KEY, binding TEXT NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS hub_chat_sources (endpoint TEXT PRIMARY KEY, machine TEXT NOT NULL, binding TEXT NOT NULL,
    link TEXT NOT NULL, remote TEXT NOT NULL, incarnation TEXT, report TEXT NOT NULL)`,
  `CREATE INDEX IF NOT EXISTS hub_chat_sources_machine ON hub_chat_sources (machine, link)`,
  `CREATE TABLE IF NOT EXISTS hub_state (key TEXT PRIMARY KEY, value INTEGER NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS machine_tombstones (name TEXT PRIMARY KEY, actor_id TEXT, user_id TEXT, at INTEGER NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS local_events (from_ep TEXT NOT NULL, to_ep TEXT NOT NULL, at INTEGER NOT NULL)`,
  `CREATE INDEX IF NOT EXISTS local_events_at ON local_events (at)`,
  `CREATE TABLE IF NOT EXISTS machine_wakes (machine TEXT PRIMARY KEY, next INTEGER NOT NULL, fails INTEGER NOT NULL, call TEXT, declined TEXT, declined_message TEXT, declined_from TEXT, declined_until INTEGER)`,
  `CREATE TABLE IF NOT EXISTS wake_limits (key TEXT PRIMARY KEY, n INTEGER NOT NULL, since INTEGER NOT NULL)`,
]

/** kinds a bridge reports for a delivery its broker made on its own machine */
export const LOCAL_EVENT_KINDS = ["message", "request", "reply", "status", "handback", "spawn"] as const
/** the most rows one `endpoints` delta of agents that became reachable carries, well under what a bridge's mirror takes */
const SURFACE_FRAME_ROWS = 512
const encoder = new TextEncoder()
/** events per `local_events` frame, recipients per event, and how far back an event's `at` may lie */
export const LOCAL_EVENTS = { perFrame: 200, recipients: 64, maxAgeMs: 300_000 } as const
const LOCAL_KEEP_MS = 3_600_000
/** remote MCP sessions without a joined endpoint: kept this long idle, and at most this many per grant */
const MCP_SESSION_IDLE_MS = 30 * DAY_MS
const MCP_SESSIONS_PER_GRANT = 64
const HASH_ID = /^[0-9a-f]{8,64}$/

const OBSERVER_METHODS = new Set(["list", "snapshot", "watch", "log", "machines", "machines_rm"])
const CLIENT_METHODS = new Set([
  "title",
  "receipts",
  "peers",
  "message",
  "leave",
  "whoami",
  "send",
  "ask",
  "ask_wait",
  "inbox",
  "ack",
  "status",
  "event",
  ...OBSERVER_METHODS,
])

type Request = { jsonrpc?: string; id?: string | number | null; method?: unknown; params?: unknown }
type Params = Record<string, unknown>

const iso = (ms: number | null): string | null => (ms === null ? null : new Date(ms).toISOString())

const reviewReasons = new Set(["review_ineligible", "review_stale", "review_required", "close_first", "reopen_first"])
function rpcError(error: unknown): { code: number; message: string; data?: { code: string; retry_after?: number } } {
  if (!(error instanceof RelayError)) return { code: -32603, message: "internal error", data: { code: "unavailable" } }
  const code = error.code === "method_not_found" ? -32601 : error.code === "invalid_params" ? -32602 : -32000
  const reason =
    error.code === "scope_refused" && typeof error.detail?.reason === "string" && reviewReasons.has(error.detail.reason) ? error.detail.reason : undefined
  const detail =
    error.code === "judge_refused"
      ? error.detail
      : error.code === "conflict" || error.detail?.op !== undefined || reason
        ? {
            ...(reason ? { reason } : {}),
            ...(error.detail?.version !== undefined ? { version: error.detail.version } : {}),
            ...(error.detail?.op !== undefined ? { op: error.detail.op } : {}),
          }
        : undefined
  return { code, message: error.message, data: { ...detail, code: error.code, ...(error.retryAfterS ? { retry_after: error.retryAfterS } : {}) } }
}

/** a topic is published to, never sent to */
function noTopic(to: unknown): void {
  const topic = [to].flat().find(isTopicAddress)
  if (topic !== undefined) throw new RelayError("invalid_params", `${String(topic).trim()} is a topic: use publish`)
}

// A thread can require a holder check, but cannot confer a trusted objectives tag.
function legacyObjectiveHold(send: SendParams): boolean {
  if (typeof send.to !== "string" || isTopicAddress(send.to) || typeof send.thread !== "string") return false
  return send.kind === "request" ? send.thread.startsWith("obj:") : send.kind === undefined && send.thread.startsWith("chat:")
}

function readObjectiveHold<T>(read: () => T): T {
  try {
    return read()
  } catch (error) {
    if (error instanceof RelayError) throw error
    throw new RelayError("unavailable", "could not verify the objectives recipient", 1)
  }
}

const TOPIC_METHODS = new Set(["topic_create", "topic_add", "topic_open", "topic_rm", "topics", "subscribe", "unsubscribe", "mute", "publish"])

/** a publish's wire result: no per-subscriber deliveries; a held one reaches nobody yet */
function publishWire(result: SendResult | Published, topic: string): PublishResult {
  if (result.held)
    return { id: result.id, thread: result.thread, hop: result.hop, topic: topic.trim(), seq: 0, reached: 0, queued: 0, refused: 0, held: result.held }
  const { deliveries: _, contacts: __, ...rest } = result as Published
  return rest as PublishResult
}

function serverFields(params: Params): void {
  for (const field of SERVER_FIELDS) if (field in params) throw new RelayError("invalid_params", `${field} is set by the relay, not the sender`)
}

function object(value: unknown, what: string): Params {
  if (value === undefined) return {}
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new RelayError("invalid_params", `${what} must be an object`)
  return value as Params
}

/** a full login: a grant that doesn't say it is unscoped counts as scoped */
const fullLogin = (grant: HubGrant): boolean => grant.scoped === false

/** a full login of the member `actorId` (null: the personal account's owner) */
const fullOf = (grant: HubGrant, actorId: string | null): boolean => fullLogin(grant) && grant.actorId === actorId

/** a full login of an org owner or admin, or of a personal account (its owner) */
const accountAdmin = (grant: HubGrant): boolean =>
  fullLogin(grant) && (grant.role === "owner" || grant.role === "admin" || ((grant.role ?? null) === null && grant.actorId === null))

/** the grant's labels over `labels`; a value that is not a label object is left for the core to refuse */
function grantLabels(grant: HubGrant, labels: unknown): unknown {
  if (!grant.labels || !Object.keys(grant.labels).length) return labels
  if (labels !== undefined && labels !== null && (typeof labels !== "object" || Array.isArray(labels))) return labels
  return { ...(labels as Record<string, unknown> | null | undefined), ...grant.labels }
}

/** each mirrored view with the grant's labels over its own */
function grantViews(grant: HubGrant, views: unknown): unknown {
  if (!grant.labels || !Array.isArray(views)) return views
  return views.map((view: unknown) =>
    view && typeof view === "object" && !Array.isArray(view) ? { ...view, labels: grantLabels(grant, (view as Params).labels) } : view,
  )
}

function listFilters(params: Params): {
  all?: boolean
  historic?: boolean
  harness?: string | undefined
  kind?: EndpointKind | undefined
  presence?: Presence | undefined
} {
  return {
    all: params.all === true,
    historic: params.historic === true,
    harness: typeof params.harness === "string" ? params.harness : undefined,
    kind: params.kind === "agent" || params.kind === "human" ? params.kind : undefined,
    presence: params.presence === "online" || params.presence === "idle" || params.presence === "offline" ? params.presence : undefined,
  }
}

/** A late write on the old core can follow a live write. Only reorder the numbered slots of each stream. */
function mergeOutbox<T>(prior: T[], live: T[], position: (entry: T) => [string, unknown] | undefined): T[] {
  if (!prior.length) return live
  if (!live.length) return prior
  const merged = prior.concat(live)
  const streams = new Map<string, { index: number; seq: number; entry: T }[]>()
  for (const [index, entry] of merged.entries()) {
    const key = position(entry)
    if (!key || typeof key[1] !== "number" || !Number.isSafeInteger(key[1])) continue
    const [stream, seq] = key
    const group = streams.get(stream) ?? []
    group.push({ index, seq, entry })
    streams.set(stream, group)
  }
  for (const group of streams.values()) {
    const ordered = group.toSorted((a, b) => a.seq - b.seq)
    group.forEach(({ index }, i) => {
      merged[index] = ordered[i]!.entry
    })
  }
  return merged
}

/** the hosted relay of one account: machines, bridges, direct clients, push and replay over a FederatedCore; pure, sockets are injected */
export class RelayHub {
  private core: FederatedCore | null = null
  /** Review support changes only once. A call awaiting the directory or judge can still emit through its original core. */
  private beforeReviews: { core: FederatedCore; pending?: ObjOutbox } | null = null
  private account = ""
  private readonly now: () => number
  private readonly waiters = new Map<string, Set<() => void>>()
  private readonly buckets = new Map<string, { rate: number; tokens: number; at: number; refused: number }>()
  private readonly mcpSockets = new Set<HubSocket>()
  private readonly transient = new Set<HubSocket>()
  private readonly gone = new Set<string>()
  private directoryRead = 0
  private directoryApplied = 0
  private directoryPending: Promise<void> | null = null
  private directoryUnavailable = false
  private readonly chatLinks = new Map<string, HubConn>()
  /** the credentials of objectives calls over HTTP still running, each with whether it has since been revoked */
  private readonly objCredentials = new Set<{ credential: string; ended: boolean }>()
  /** the credentials ended lately, with when, so that a call the Worker vouched for just before is still refused once it arrives */
  private readonly endedCredentials = new Map<string, number>()
  /** the asks and chat turns being sent, by caller and client_id: a retry meanwhile is told to wait */
  private readonly objSending = new Set<string>()
  private objRetryAt: number | null = null
  /** recent events and chat turns published to a dashboard */
  private readonly objPublished = new Set<string>()
  /** per machine, the full mirror its bridge is sending in several frames; lost on eviction, which only skips that sync's offline sweep */
  private readonly syncs = new SyncTracker()
  /** frames a bridge gets right after its hello's response: the machines that hello named in `follow`, then any announcement made meanwhile */
  private readonly followUps = new Map<HubSocket, string[]>()
  private stored: number | null = null
  private retryAt: number | null = null
  private denied: Map<string, number> | null = null
  private xcounters: XCounters | null = null
  private xkey: string | null = null
  private readonly limits: Readonly<HubLimits>
  private judgeConfig: { policy: JudgePolicy; options: HubJudgeOptions } | null = null
  /** undefined until checked, null when the store has no holds table */
  private gate: JudgeGate | null | undefined
  private readonly wakeOptions: Readonly<HubWakeOptions>
  /** machine waker calls and queued-mail scans still running, whose waking deadline or retry storage does not hold yet */
  private wakeCalls = 0
  /** bridge links that have not finished their first full mirror, by connection id; lost on eviction, which only admits more */
  private readonly handshakes = new Map<string, { machine: string; at: number }>()
  readonly instance: string

  constructor(private readonly deps: HubDeps) {
    this.now = deps.now ?? Date.now
    const limits = { ...HUB_LIMITS, ...deps.limits }
    for (const key of Object.keys(limits) as (keyof HubLimits)[]) {
      if (limits[key] == null || limits[key] === 0) {
        limits[key] = HUB_DURATIONS.some((duration) => duration === key) ? HUB_LIMITS[key] : Infinity
      }
    }
    this.limits = limits
    this.instance = deps.instance ?? newId("hub")
    for (const key of HUB_DURATIONS) if (!Number.isFinite(this.limits[key])) throw new RangeError(`hub limit ${key} must be finite`)
    const debounceS = deps.wake?.debounceS ?? HUB_WAKE.debounceS
    this.wakeOptions = { ...HUB_WAKE, debounceS, wakingTimeoutS: debounceS, ...deps.wake }
    for (const key of WAKE_DURATIONS) {
      const value = this.wakeOptions[key]
      if (!Number.isFinite(value) || value < 0) throw new RangeError(`hub wake option ${key} must be a finite number of seconds`)
    }
    for (const key of ["senderAccountPerHour", "targetPerHour", "declineHoldS"] as const) {
      const value = this.wakeOptions[key]
      if (Number.isNaN(value) || value < 0) throw new RangeError(`hub wake option ${key} must be a number, or Infinity`)
    }
  }

  /** idempotent: migrates and records the account handle (the address user part, e.g. "ada"); call before handling each request */
  init(account: { user: string }): void {
    if (this.core && this.account === account.user) return
    if (this.deps.reviews === false) this.deps.log?.("relay_obj_review_guards_unavailable", { account: account.user })
    const core = this.buildCore(account.user, this.deps.reviews !== false)
    if (!this.core) JudgeGate.recover(this.deps.sql)
    this.chatLinks.clear()
    for (const { conn } of this.deps.sockets()) if (conn.chatSources) this.chatLinks.set(conn.id, conn)
    this.core = core
    this.beforeReviews = null
    this.objRetryAt = null
    this.gate = undefined
    this.account = account.user
    if (this.deps.crossAccount) {
      this.xkey = core.xstate("key", () => randomHex(32))
      this.xcounters = new XCounters(this.deps.sql, this.now, this.contactCaps())
    }
  }

  enableReviews(): void {
    if (this.core && this.deps.reviews === false) {
      const core = this.buildCore(this.account, true)
      this.beforeReviews = { core: this.core, pending: this.core.takeObjOutbox() }
      this.core = core
    }
    this.deps.reviews = true
  }

  private buildCore(user: string, reviews: boolean): FederatedCore {
    const core = new FederatedCore(this.deps.sql, {
      user,
      limits: this.limits,
      ...(this.deps.hostWriteFails ? { hostWriteFails: this.deps.hostWriteFails } : {}),
      now: () => this.retryAt ?? this.now(),
      hash: this.deps.hash,
      ...(this.deps.transaction ? { transaction: this.deps.transaction } : {}),
      auth: "account",
      endpointCap: this.limits.endpoints,
      refusalsPerMinute: this.limits.refusalsPerMinute,
      capEverySender: true,
      xinbox: this.deps.crossAccount !== undefined,
      ...(this.deps.topics === false
        ? {}
        : {
            topics: {
              admits: (machine: string | null) => machine === null || this.topicMachine(machine),
              bridged: (machine: string) => one<{ kind: string }>(this.deps.sql, `SELECT kind FROM machines WHERE name = ?`, machine)?.kind === "bridge",
            },
          }),
      endpointRetireS: Number.POSITIVE_INFINITY,
      historicAfterS: this.limits.historicAfterS,
      objectivesHub: this.deps.objectives !== false,
      authoritativeDirectory: !!this.deps.objDirectory,
      reviews,
      objChatLinked: (machine, binding, link) => {
        const conn = this.chatLinks.get(link)
        return (
          conn?.role === "bridge" &&
          conn.machine === machine &&
          conn.grantBinding === binding &&
          conn.chatSources === true &&
          !this.gone.has(link) &&
          conn.grant.expiresAt > this.now()
        )
      },
      objLimits: Object.fromEntries(Object.keys(OBJ_LIMITS).map((key) => [key, this.limits[key as keyof ObjLimits]])) as Partial<ObjLimits>,
      objTombstone: (machine) => one<{ actor: string | null }>(this.deps.sql, "SELECT actor_id AS actor FROM machine_tombstones WHERE name = ?", machine),
      objDirectClaim: (machine, endpoint) => {
        for (const { conn } of [...this.deps.sockets(), ...this.transient]) {
          if (conn.role !== "client" || conn.endpoint !== endpoint || conn.machine !== machine || this.gone.has(conn.id)) continue
          if (conn.grant.expiresAt > this.now() && this.currentBinding(conn)) return { actor: conn.grant.actorId }
        }
        return undefined
      },
      objBinder: (machine) => {
        const bound = this.boundBy(machine)
        return bound && { actor: bound.actor_id ?? null }
      },
    })
    this.tx(() => {
      for (const statement of HUB_MIGRATION) this.deps.sql.all(statement)
      const columns = this.deps.sql.all<{ name: string }>(`PRAGMA table_info(machines)`).map((c) => c.name)
      if (!columns.includes("user_id")) this.deps.sql.all(`ALTER TABLE machines ADD COLUMN user_id TEXT`)
      if (!columns.includes("actor_id")) this.deps.sql.all(`ALTER TABLE machines ADD COLUMN actor_id TEXT`)
      if (!columns.includes("wake_url")) this.deps.sql.all(`ALTER TABLE machines ADD COLUMN wake_url TEXT`)
      if (!columns.includes("wake_secret")) this.deps.sql.all(`ALTER TABLE machines ADD COLUMN wake_secret TEXT`)
      if (!columns.includes("topics")) this.deps.sql.all(`ALTER TABLE machines ADD COLUMN topics INTEGER`)
      if (!columns.includes("objectives")) this.deps.sql.all(`ALTER TABLE machines ADD COLUMN objectives INTEGER`)
      if (!columns.includes("grant_binding")) this.deps.sql.all(`ALTER TABLE machines ADD COLUMN grant_binding TEXT`)
      // Keep the last reporting connection id through disconnect. NULL means legacy.
      if (!columns.includes("chat_sources")) this.deps.sql.all(`ALTER TABLE machines ADD COLUMN chat_sources TEXT`)
      const wakeColumns = this.deps.sql.all<{ name: string }>(`PRAGMA table_info(machine_wakes)`).map((c) => c.name)
      if (!wakeColumns.includes("retry_at")) this.deps.sql.all(`ALTER TABLE machine_wakes ADD COLUMN retry_at INTEGER`)
      core.migrate()
      migrateStats(this.deps.sql, this.now())
    })
    return core
  }

  private contactCaps() {
    return {
      ...XLIMITS,
      hopMax: this.limits.hopMax,
      threadMax: this.limits.threadMax,
      pairPerMinute: this.limits.contactPerMinute,
      pairPerHour: this.limits.contactPerHour,
      accountPerDay: this.limits.contactPerDay,
      accountPerDayMax: this.limits.contactPerDayMax,
    }
  }

  /** forgets the core and in-memory state after the object's storage was deleted; the next init migrates afresh */
  reset(): void {
    this.core = null
    this.beforeReviews = null
    this.objRetryAt = null
    this.objPublished.clear()
    this.account = ""
    this.stored = null
    this.denied = null
    this.xcounters = null
    this.xkey = null
    this.gate = undefined
    this.buckets.clear()
    this.gone.clear()
    this.chatLinks.clear()
  }

  /**
   * judges this account's own sends (client send and ask, bridge forward) before delivery; sends to other accounts are left to the
   * cross-account gate. Turning off judging leaves stored holds available for review
   */
  configureJudge(policy: JudgePolicy | undefined, options: HubJudgeOptions = { env: {} }): void {
    this.judgeConfig = policy && policy.mode !== "off" ? { policy, options } : null
    if (this.judgeConfig || this.gate) this.gate = undefined
  }

  /** the held messages, newest first, without bodies */
  holds(state?: string): HoldView[] {
    return this.judged().holds(state)
  }

  /** one hold with its body while it waits */
  holdShow(id: string): ReturnType<JudgeGate["show"]> {
    return this.judged().show(id)
  }

  /** delivers a held message as its sender, every send check run again */
  async holdRelease(id: string, options: { redacted?: boolean; by: string }): Promise<SendResult> {
    const gate = this.judged()
    if (!this.deps.transaction) throw new RelayError("unavailable", "this host cannot release holds atomically")
    const core = this.relay
    const saved = readObjectiveHold(() => {
      const kept = core.objState(`hold:${id}`)
      return kept ? (JSON.parse(kept) as ObjTag | { chat: string; seq: number }) : null
    })
    const released = await gate.release(id, options, (from, send, origin) => {
      if (saved && !("chat" in saved) && !origin.obj?.comment) origin.obj = saved
      if (!saved || !("chat" in saved) || !origin.release) return this.deliverJudged(from, send, origin)
      origin.obj ??= { via: null, obj: null }
      if (!origin.objHolder) {
        const chat = readObjectiveHold(() => one<{ endpoint_id: string | null }>(this.deps.sql, "SELECT endpoint_id FROM obj_chats WHERE id = ?", saved.chat))
        if (chat?.endpoint_id) origin.obj.to = chat.endpoint_id
      }
      const { resolve } = origin.release
      let settling = false
      origin.release.resolve = () => {
        resolve()
        settling = true
        core.objectives.chatSent(saved.chat, saved.seq)
        core.objState(`hold:${id}`, "")
        settling = false
      }
      // Only a failed turn write inside the rolled-back send can retry under this claim.
      return this.deliverJudged(from, send, origin).catch((error) => {
        if (!settling) throw error
        return this.deliverJudged(from, send, origin)
      })
    })
    if (saved && typeof released.id === "string") {
      if (!("chat" in saved)) this.afterCommit("holdRelease", () => core.objState(`hold:${id}`, ""), id)
      this.afterCommit("holdRelease", () => this.objFlush(), id)
    }
    return released
  }

  /** refuses a held message: never delivered, its sender told why */
  holdRefuse(id: string, reason: string, by: string): HoldView {
    const refused = this.judged().refuse(id, reason, by)
    this.objHoldDropped(id)
    return refused
  }

  /** a hold refused or expired unreviewed: a chat turn it carried is taken back, and the hold is forgotten */
  private objHoldDropped(id: string): void {
    const kept = this.core ? this.relay.objState(`hold:${id}`) : null
    if (!kept) return
    const turn = JSON.parse(kept) as { chat?: string; seq?: number }
    this.relay.objState(`hold:${id}`, "")
    if (typeof turn.chat === "string") this.relay.objectives.chatUnsend(turn.chat, Number(turn.seq))
  }

  /** a fresh connection state for an accepted socket */
  static connection(grant: HubGrant): HubConn {
    return { id: newId("conn"), grant, role: "new", machine: null, endpoint: null, watching: false, subscribed: false }
  }

  /** a socket would exceed the `sockets` limit: the host refuses it (429) instead of accepting */
  full(): boolean {
    return this.deps.sockets().length >= this.limits.sockets
  }

  /** one JSON-RPC text frame from a socket; replies and pushes go out through socket.send */
  async message(socket: HubSocket, text: string | ArrayBuffer | ArrayBufferView): Promise<void> {
    if (typeof text !== "string") {
      this.write(socket, { jsonrpc: "2.0", id: null, error: { code: -32600, message: "text frames required", data: { code: "invalid_params" } } })
      return
    }
    if (new TextEncoder().encode(text).length > this.limits.frameBytes) {
      this.write(socket, { jsonrpc: "2.0", id: null, error: rpcError(new RelayError("too_large", `a frame is at most ${this.limits.frameBytes} bytes`)) })
      socket.close(1009, "frame too large")
      this.closed(socket)
      return
    }
    const parsed = parseFrame(text)
    if ("refusal" in parsed) {
      this.write(socket, parsed.refusal)
      return
    }
    const request = parsed.value
    if (!request || typeof request !== "object" || Array.isArray(request)) {
      this.write(socket, { jsonrpc: "2.0", id: null, error: { code: -32600, message: "one JSON-RPC request per frame" } })
      return
    }
    const response = await this.handle(socket, request as Request)
    this.afterCommit("surface", () => this.surface())
    const follow = this.followUps.get(socket)
    this.followUps.delete(socket)
    if (response) this.write(socket, response)
    for (const frame of follow ?? []) this.writeText(socket, frame)
  }

  /** the socket closed (any reason) */
  closed(socket: HubSocket): void {
    this.release(socket, false)
  }

  async mcp(grant: HubGrant, request: McpRequest): Promise<McpResponse> {
    const headers: Record<string, string> = { "content-type": "application/json" }
    const response = (body: unknown, status = 200): McpResponse => ({ status, headers, body })
    const key = request.session ? `session:${grant.tokenId}:${request.session}` : null
    if (request.method === "GET") return response(null, 405)
    if (request.method === "DELETE") {
      if (key) {
        this.deps.sql.all(`DELETE FROM mcp_bindings WHERE key = ?`, key)
        this.deps.sql.all(`DELETE FROM mcp_sessions WHERE key = ?`, key)
      }
      return response(null, request.session ? 204 : 405)
    }
    if (request.method !== "POST") return response(null, 405)
    const body = request.body
    const error = (id: unknown, code: number, message: string) => response({ jsonrpc: "2.0", id, error: { code, message } })
    if (!body || typeof body !== "object" || Array.isArray(body)) return error(null, -32600, "a request is a JSON object")
    const rpc = body as Params
    const id = rpc.id ?? null
    if (rpc.jsonrpc !== "2.0" || typeof rpc.method !== "string" || (id !== null && typeof id !== "string" && typeof id !== "number"))
      return error(null, -32600, "invalid request")
    if (!("id" in rpc)) return response(null, 202)
    const result = (value: unknown) => response({ jsonrpc: "2.0", id, result: value })
    const params = rpc.params && typeof rpc.params === "object" && !Array.isArray(rpc.params) ? (rpc.params as Params) : {}
    if (rpc.method === "initialize") {
      this.mcpMachine(grant, request.client)
      const session = crypto.randomUUID()
      headers["mcp-session-id"] = session
      const info = params.clientInfo as { name?: unknown } | undefined
      const harness =
        typeof info?.name === "string"
          ? info.name
              .toLowerCase()
              .replace(/[^a-z0-9._-]/g, "")
              .replace(/^[^a-z0-9]+/, "")
              .slice(0, 32) || request.client
          : request.client
      const now = this.now()
      this.deps.sql.all(
        `INSERT INTO mcp_sessions (key, token_id, harness, last_seen) VALUES (?, ?, ?, ?)`,
        `session:${grant.tokenId}:${session}`,
        grant.tokenId,
        harness,
        now,
      )
      this.deps.sql.all(
        `DELETE FROM mcp_sessions WHERE token_id = ? AND key NOT IN (SELECT key FROM mcp_bindings) AND (last_seen <= ? OR key NOT IN (SELECT key FROM mcp_sessions WHERE token_id = ? ORDER BY last_seen DESC, rowid DESC LIMIT ?))`,
        grant.tokenId,
        now - MCP_SESSION_IDLE_MS,
        grant.tokenId,
        MCP_SESSIONS_PER_GRANT,
      )
      return result({
        protocolVersion: (MCP_PROTOCOLS as readonly unknown[]).includes(params.protocolVersion) ? params.protocolVersion : MCP_PROTOCOLS[0],
        capabilities: { tools: {} },
        serverInfo: { name: "scp", version: PROTOCOL },
        instructions: `${PREAMBLE}\n\nUse relay_list and relay_peers to find agents in your account. Use relay_send or relay_ask to message them.\nRead mail with relay_inbox and answer with relay_reply. Mail is seen only at the next tool call.\nUse relay_join to choose a session endpoint and relay_leave to leave it. Keep your title and status current.`,
      })
    }
    if (rpc.method === "ping") return result({})
    if (rpc.method === "tools/list") return result({ tools: REMOTE_TOOLS })
    if (rpc.method !== "tools/call") return error(id, -32601, `method not found: ${rpc.method}`)
    const socket: HubSocket = { conn: RelayHub.connection(grant), send: () => {}, close: () => {} }
    this.transient.add(socket)
    this.mcpSockets.add(socket)
    let output: ToolResult
    let code = "ok"
    let fresh: string | null = null
    const call: McpCall = async <T>(method: string, args: Params = {}): Promise<T> => {
      this.refuseDenied(socket)
      this.spend(socket, method, args)
      return (await this.dispatch(socket, method, args)) as T
    }
    try {
      this.refuseDenied(socket)
      const machine = this.mcpMachine(grant, request.client)
      const name = typeof params.name === "string" ? params.name : ""
      const args = name === "relay_join" ? object(params.arguments, "arguments") : {}
      const sessionBinding = key ? one<McpBinding>(this.deps.sql, `SELECT * FROM mcp_bindings WHERE key = ?`, key) : undefined
      const bindingKey = name === "relay_join" && key ? key : sessionBinding ? key! : `grant:${grant.tokenId}`
      let binding = one<McpBinding>(this.deps.sql, `SELECT * FROM mcp_bindings WHERE key = ?`, bindingKey)
      const issued = key ? one<{ harness: string }>(this.deps.sql, `SELECT harness FROM mcp_sessions WHERE key = ?`, key) : undefined
      if (issued) this.deps.sql.all(`UPDATE mcp_sessions SET last_seen = ? WHERE key = ?`, this.now(), key)
      if (name === "relay_join") {
        if (!key) throw new RelayError("invalid_params", "relay_join requires a session id")
        if (!issued && !binding) throw new RelayError("invalid_params", "unknown session id; initialize again")
        const handle = mcpString(args, "name", true)
        if (!validHandle(handle)) throw new RelayError("invalid_params", `${JSON.stringify(handle)} is not a valid agent handle`)
        const base = `${handle.slice(0, 57)}-`
        if (binding && binding.handle !== handle && !(binding.handle.startsWith(base) && /^\d+$/.test(binding.handle.slice(base.length))))
          throw new RelayError("invalid_params", "leave before choosing another name")
        if (!binding) {
          let chosen = handle
          for (
            let suffix = 2;
            chosen === request.client || one(this.deps.sql, `SELECT 1 FROM mcp_bindings WHERE machine = ? AND handle = ?`, machine, chosen);
            suffix++
          ) {
            chosen = `${handle.slice(0, 57)}-${suffix}`
          }
          this.deps.sql.all(
            `INSERT INTO mcp_bindings (key, token_id, machine, resume, handle, last_seen) VALUES (?, ?, ?, NULL, ?, ?)`,
            bindingKey,
            grant.tokenId,
            machine,
            chosen,
            this.now(),
          )
          fresh = bindingKey
        }
      } else if (!binding) {
        this.deps.sql.all(
          `INSERT INTO mcp_bindings (key, token_id, machine, resume, handle, last_seen) VALUES (?, ?, ?, NULL, ?, ?)`,
          bindingKey,
          grant.tokenId,
          machine,
          request.client,
          this.now(),
        )
      }
      binding = one<McpBinding>(this.deps.sql, `SELECT * FROM mcp_bindings WHERE key = ?`, bindingKey)!
      const harness = issued?.harness ?? request.client
      const claim = { handle: binding.handle, harness, labels: { ...grant.labels, client: request.client }, in: ["*"], out: ["*"] }
      socket.conn.grant = { ...grant, labels: { ...grant.labels, client: request.client } }
      const connect = (args: Params) => {
        this.refuseDenied(socket)
        this.spend(socket, "hello", args)
        return this.hello(socket, args) as { endpoint: EndpointView; token?: string }
      }
      let hello: { endpoint: EndpointView; token?: string }
      try {
        hello = connect({ protocol: PROTOCOL, machine, ...(binding.resume ? { resume: binding.resume } : { claim }) })
      } catch (err) {
        if (!binding.resume || !(err instanceof RelayError) || !["unauthorized", "not_found", "stale"].includes(err.code)) throw err
        hello = connect({ protocol: PROTOCOL, machine, claim })
      }
      fresh = null
      this.deps.sql.all(`UPDATE mcp_bindings SET resume = ?, last_seen = ? WHERE key = ?`, hello.token ?? binding.resume, this.now(), bindingKey)
      const toolArgs = object(params.arguments, "arguments")
      if (JSON.stringify(toolArgs).length > this.limits.frameBytes) throw new RelayError("too_large", "tool arguments exceed the frame limit")
      if (name === "relay_join") output = mcpText(`joined the relay as ${hello.endpoint.address}`)
      else if (name === "relay_leave") {
        const view = await call<EndpointView>("leave")
        socket.conn.endpoint = null
        this.deps.sql.all(`DELETE FROM mcp_bindings WHERE key = ?`, bindingKey)
        output = mcpText(`${view.address} left the relay`)
      } else {
        if (!REMOTE_TOOLS.some((tool) => tool.name === name)) throw new RelayError("method_not_found", `no tool ${name}`)
        output = await remoteTool(name, toolArgs, call, hello.endpoint)
      }
    } catch (err) {
      if (fresh) this.deps.sql.all(`DELETE FROM mcp_bindings WHERE key = ?`, fresh)
      code = err instanceof RelayError ? err.code : err instanceof ToolInputError ? "invalid_params" : "unavailable"
      output = mcpText(`${code}: ${err instanceof Error ? err.message : "tool failed"}`, true)
    }
    try {
      const stored = key ? one<McpBinding>(this.deps.sql, `SELECT * FROM mcp_bindings WHERE key = ?`, key) : undefined
      const fallback = stored ?? one<McpBinding>(this.deps.sql, `SELECT * FROM mcp_bindings WHERE key = ?`, `grant:${grant.tokenId}`)
      const endpoint =
        socket.conn.endpoint ??
        (fallback?.resume
          ? one<{ id: string }>(this.deps.sql, `SELECT id FROM endpoints WHERE token_hash = ?`, this.deps.hash(fallback.resume))?.id
          : undefined)
      const unread = endpoint
        ? one<{ n: number }>(
            this.deps.sql,
            `SELECT COUNT(*) AS n FROM deliveries WHERE endpoint = ? AND acked_at IS NULL AND expires_at > ?`,
            endpoint,
            this.now(),
          )!.n
        : 0
      const line = unread ? `${unread} unread: call relay_inbox` : "0 unread"
      const rendered = output.content.map((part) => part.text).join("\n")
      output.content = [{ type: "text", text: `${rendered.length > 149_800 ? `${rendered.slice(0, 149_750)}\noutput truncated` : rendered}\n${line}` }]
      if (output.structuredContent) output.structuredContent.unread = unread
      else output._meta = { unread }
      return result(output)
    } finally {
      this.deps.log?.("mcp_call", { tool: REMOTE_TOOLS.some((tool) => tool.name === params.name) ? params.name : "unknown", code })
      this.closed(socket)
      this.transient.delete(socket)
      this.mcpSockets.delete(socket)
    }
  }

  private mcpMachine(grant: HubGrant, client: string): string {
    if (!MACHINE_NAME.test(client) || client.length > 27) throw new RelayError("invalid_params", "client must be a machine name")
    const stored = one<{ machine: string }>(this.deps.sql, `SELECT machine FROM mcp_machines WHERE token_id = ?`, grant.tokenId)
    if (stored) return stored.machine
    let machine: string
    do {
      machine = `${client}-${randomHex(2)}`
    } while (
      one(
        this.deps.sql,
        `SELECT 1 FROM machines WHERE name = ? UNION SELECT 1 FROM mcp_machines WHERE machine = ? UNION SELECT 1 FROM machine_tombstones WHERE name = ?`,
        machine,
        machine,
        machine,
      )
    )
    this.deps.sql.all(`INSERT INTO mcp_machines (token_id, machine, created_at) VALUES (?, ?, ?)`, grant.tokenId, machine, this.now())
    return machine
  }

  /** a request or batch on a short-lived connection */
  async batch(grant: HubGrant, body: unknown): Promise<unknown> {
    if (JSON.stringify(body ?? null).length > this.limits.frameBytes) {
      return { jsonrpc: "2.0", id: null, error: rpcError(new RelayError("too_large", `a request is at most ${this.limits.frameBytes} bytes`)) }
    }
    const requests = Array.isArray(body) ? body : [body]
    if (!requests.length) return { jsonrpc: "2.0", id: null, error: { code: -32600, message: "an empty batch" } }
    const socket: HubSocket = { conn: RelayHub.connection(grant), send: () => {}, close: () => {} }
    this.transient.add(socket)
    const responses: unknown[] = []
    try {
      for (const request of requests) {
        if (!request || typeof request !== "object" || Array.isArray(request)) {
          responses.push({ jsonrpc: "2.0", id: null, error: { code: -32600, message: "a request is an object" } })
          continue
        }
        const response = await this.handle(socket, request as Request)
        if (response) responses.push(response)
      }
    } finally {
      this.closed(socket)
      this.transient.delete(socket)
    }
    return Array.isArray(body) ? responses : (responses[0] ?? null)
  }

  /**
   * closes every socket (and in-flight /rpc call) whose grant matches with 1008, audits it, and unbinds the machines
   * the matching grants bound behind a tombstone of their member, keeping their endpoint rows and queued messages;
   * returns how many closed
   */
  revoke(match: { tokenId?: string; userId?: string; actorId?: string }): number {
    const keys = (Object.entries(match) as [keyof HubGrant, string | undefined][]).filter(([, value]) => value !== undefined)
    if (!keys.length) return 0
    let closed = 0
    const tokens = new Set(match.tokenId !== undefined ? [match.tokenId] : [])
    for (const socket of [...this.deps.sockets(), ...this.transient]) {
      if (this.gone.has(socket.conn.id) || !keys.every(([key, value]) => socket.conn.grant[key] === value)) continue
      tokens.add(socket.conn.grant.tokenId)
      this.kick(socket, "the token was revoked")
      closed++
    }
    if (closed) this.relay.record("revoke", null, null, { sockets: closed })
    if (match.tokenId !== undefined) this.endCredential(match.tokenId)
    const columns = match.tokenId !== undefined ? [["token_id", match.tokenId]] : keys.map(([key, value]) => [key === "userId" ? "user_id" : "actor_id", value])
    const where = columns.map(([column]) => `${column} = ?`).join(" AND ")
    const now = this.now()
    const member = match.actorId !== undefined && match.tokenId === undefined && this.deps.objectives !== false ? `mb_${match.actorId}` : null
    this.relay.identityTransaction(() => {
      if (member) this.relay.endMember(member)
      const values = columns.map(([, value]) => value!)
      const rows = this.deps.sql.all<{ name: string; token_id: string; actor_id: string | null; user_id: string | null }>(
        `SELECT name, token_id, actor_id, user_id FROM machines WHERE ${where}`,
        ...values,
      )
      this.relay.changeBindings(
        rows.map((r) => r.name),
        () => {
          this.deps.sql.all(`DELETE FROM machines WHERE ${where}`, ...values)
          for (const row of rows) {
            tokens.add(row.token_id)
            this.deps.sql.all(`DELETE FROM hub_chat_sources WHERE machine = ?`, row.name)
            this.deps.sql.all(
              `INSERT OR REPLACE INTO machine_tombstones (name, actor_id, user_id, at) VALUES (?, ?, ?, ?)`,
              row.name,
              row.actor_id,
              row.user_id,
              now,
            )
            this.relay.record("machine_unbind", null, row.name, { machine: row.name })
          }
        },
      )
    })
    if (member) {
      // A committed removal invalidates older reads. Only a full snapshot advances directoryApplied.
      this.directoryRead++
      this.directoryPending = null
    }
    if (this.deps.objectives !== false) this.objFlush()
    const denied = this.deniedGrants()
    for (const token of tokens) {
      denied.set(DENIED + token, now)
      this.setState(DENIED + token, now)
      for (const table of ["mcp_sessions", "mcp_bindings", "mcp_machines"]) this.deps.sql.all(`DELETE FROM ${table} WHERE token_id = ?`, token)
    }
    this.deps.log?.("relay_action", { account: this.account, method: "revoke", sockets: closed })
    return closed
  }

  /**
   * the host's alarm: revalidates each socket's grant and sweeps; returns the next alarm time in ms, or null. A failed
   * check closes with 1008, an expired grant with 4001 (reconnect for a new one). A check that throws keeps the
   * sockets and retries in 30 s; once a token's checks kept throwing for the `revalidateMs` limit its sockets close
   * with the retryable 1013.
   */
  async alarm(validate: (grant: HubGrant) => Promise<boolean>): Promise<number | null> {
    const now = this.now()
    this.xcounters?.trueUp()
    const checks = new Map<string, Promise<boolean | null>>()
    const erroring = new Set<string>()
    const open: { socket: HubSocket; check: Promise<boolean | null> }[] = []
    for (const socket of [...this.deps.sockets()]) {
      const grant = socket.conn.grant
      if (grant.expiresAt <= now) {
        this.kick(socket, GRANT_EXPIRED, 4001)
        continue
      }
      const key = JSON.stringify([grant.tokenId, grant.userId, grant.actorId, grant.expiresAt, grant.scoped, grant.role])
      let check = checks.get(key)
      if (!check) {
        check = validate(grant).catch((error: unknown) => {
          this.deps.log?.("relay_revalidate_error", { account: this.account, error: error instanceof Error ? error.name : "error" })
          return null
        })
        checks.set(key, check)
      }
      open.push({ socket, check })
    }
    for (const { socket, check } of open) {
      const grant = socket.conn.grant
      const valid = await check
      if (valid === false) {
        this.kick(socket, "the token is no longer valid")
      } else if (valid === null) {
        erroring.add(grant.tokenId)
        const key = REVALIDATE_ERROR + grant.tokenId
        let since = this.state(key)
        if (since === null) {
          since = now
          this.setState(key, since)
        }
        if (now - since >= this.limits.revalidateMs) this.kick(socket, "the token could not be revalidated, try again", 1013)
      }
    }
    for (const { key } of this.deps.sql.all<{ key: string }>(`SELECT key FROM hub_state WHERE key LIKE ?`, `${REVALIDATE_ERROR}%`)) {
      const tokenId = key.slice(REVALIDATE_ERROR.length)
      const lingering = this.deps.sockets().some((s) => s.conn.grant.tokenId === tokenId && !this.gone.has(s.conn.id))
      if (!erroring.has(tokenId) || !lingering) this.deps.sql.all(`DELETE FROM hub_state WHERE key = ?`, key)
    }
    this.setState("last_validated", now)
    const retry = this.objRetryAt !== null && this.objRetryAt <= now
    if (retry) this.objRetryAt = null
    const listed = this.deps.objDirectory && this.deps.objectives !== false && this.holdsObjectives() ? await this.tryObjDirectory() : undefined
    if (retry && (this.directoryUnavailable || this.directoryPending)) this.objRetryAt ??= this.now() + FederatedCore.OBJ_RETRY_MS
    if (now - (this.state("last_sweep") ?? 0) >= SWEEP_MS) {
      this.relay.sweep()
      if (this.deps.objectives !== false) {
        this.objFlush()
        this.deps.sql.all(
          `DELETE FROM hub_chat_binding WHERE NOT EXISTS (SELECT 1 FROM obj_chats WHERE id = hub_chat_binding.chat AND (ended_at IS NULL OR ended_at > ?))`,
          now - DAY_MS,
        )
      }
      this.deps.sql.all(`DELETE FROM local_events WHERE at <= ?`, now - LOCAL_KEEP_MS)
      this.deps.sql.all(`DELETE FROM mcp_sessions WHERE last_seen <= ? AND key NOT IN (SELECT key FROM mcp_bindings)`, now - MCP_SESSION_IDLE_MS)
      this.expireMachines(now)
      this.forgetTombstones(now)
      if (this.deps.objectives !== false) this.objFlush()
      const denied = this.deniedGrants()
      for (const [key, at] of denied) {
        if (at > now - this.limits.deniedS * 1000) continue
        denied.delete(key)
        this.deps.sql.all(`DELETE FROM hub_state WHERE key = ?`, key)
      }
      this.stored = null
      this.gone.clear()
      for (const [key, bucket] of this.buckets) if (bucket.tokens + ((now - bucket.at) * bucket.rate) / 60_000 >= bucket.rate) this.buckets.delete(key)
      this.xcounters?.prune()
      this.deps.sql.all(`DELETE FROM wake_limits WHERE since <= ?`, now - WAKE_HOUR_MS)
      this.deps.sql.all(`DELETE FROM machine_wakes WHERE machine NOT IN (SELECT name FROM machines)`)
      this.reviewGate()?.sweep()
      this.setState("last_sweep", now)
    } else if (retry) {
      this.objFlush()
    }
    if (this.idle(now)) {
      if (this.state("idle_since") === null) this.setState("idle_since", now)
    } else {
      this.deps.sql.all(`DELETE FROM hub_state WHERE key = 'idle_since'`)
    }
    for (const view of this.relay.endWaking(now)) this.wokeNot(view)
    const unheld = this.deps.sql.all<{ machine: string }>(
      `UPDATE machine_wakes SET declined = NULL, declined_message = NULL, declined_from = NULL, declined_until = NULL WHERE MAX(declined_until, next + ?) <= ? RETURNING machine`,
      this.declineRetryMs(),
      now,
    )
    const retried = this.deps.sql.all<{ machine: string }>(
      `UPDATE machine_wakes SET retry_at = NULL WHERE MAX(retry_at, next + ?) <= ? RETURNING machine`,
      this.declineRetryMs(),
      now,
    )
    const retrying = new Set(retried.map((row) => row.machine))
    await this.wakeQueued([...new Set([...unheld.map((row) => row.machine), ...retrying])], retrying, listed)
    return this.nextAlarm()
  }

  /** the next grant check, sweep, retention, objectives retry or wake deadline, or null when the hub holds nothing */
  nextAlarm(): number | null {
    const now = this.now()
    const trueUp = this.xcounters?.dueAt() ?? null
    const held = this.retentionAlarm(now)
    const stored = this.core?.wakingDue() ?? null
    const running = this.wakeCalls > 0 ? now + MACHINE_WAKE_TIMEOUT_MS + this.wakeOptions.wakingTimeoutS * 1000 : null
    const waking = stored === null || running === null ? (stored ?? running) : Math.min(stored, running)
    const unheld =
      one<{ at: number | null }>(
        this.deps.sql,
        `SELECT MIN(at) AS at FROM (SELECT MAX(declined_until, next + ?) AS at FROM machine_wakes WHERE declined_until IS NOT NULL
         UNION ALL SELECT MAX(retry_at, next + ?) AS at FROM machine_wakes WHERE retry_at IS NOT NULL)`,
        this.declineRetryMs(),
        this.declineRetryMs(),
      )?.at ?? null
    const deadlines = [held, trueUp, this.objRetryAt, waking === null ? null : Math.max(waking, now), unheld === null ? null : Math.max(unheld, now)]
    const retention = deadlines.reduce<number | null>((at, next) => (next === null ? at : at === null ? next : Math.min(at, next)), null)
    const sockets = this.deps.sockets()
    if (!sockets.length) return retention
    let validated = this.state("last_validated")
    if (validated === null) {
      validated = now
      this.setState("last_validated", validated)
    }
    let swept = this.state("last_sweep")
    if (swept === null) {
      swept = now
      this.setState("last_sweep", swept)
    }
    const retrying = one(this.deps.sql, `SELECT 1 FROM hub_state WHERE key LIKE ? LIMIT 1`, `${REVALIDATE_ERROR}%`) !== undefined
    return Math.min(
      validated + (retrying ? REVALIDATE_RETRY_MS : this.limits.revalidateMs),
      swept + SWEEP_MS,
      retention ?? Number.POSITIVE_INFINITY,
      ...sockets.map((s) => s.conn.grant.expiresAt),
    )
  }

  /** the account held no machines, tombstones, sockets, queued messages or objectives for the `idlePurgeS` limit: the object may delete its storage */
  purgeDue(): boolean {
    const since = this.state("idle_since")
    return since !== null && this.now() - since >= this.limits.idlePurgeS * 1000 && this.idle(this.now())
  }

  /** while the hub holds rows: the earliest unacked delivery's expiry, at most a day and at least a minute away */
  private retentionAlarm(now: number): number | null {
    const sql = this.deps.sql
    const held = one<{ held: number }>(
      sql,
      `SELECT EXISTS (SELECT 1 FROM machines) OR EXISTS (SELECT 1 FROM machine_tombstones) OR EXISTS (SELECT 1 FROM endpoints WHERE handle NOT IN (?, ?))
       OR EXISTS (SELECT 1 FROM messages) OR EXISTS (SELECT 1 FROM deliveries) OR EXISTS (SELECT 1 FROM audit) AS held`,
      HUMAN_HANDLE,
      SYSTEM_HANDLE,
    )!.held
    if (!held && !this.holdsObjectives()) return null
    const expiry = one<{ at: number | null }>(sql, `SELECT MIN(expires_at) AS at FROM deliveries WHERE acked_at IS NULL`)!.at
    return Math.max(now + MIN_ALARM_MS, Math.min(expiry ?? Number.POSITIVE_INFINITY, now + DAY_MS))
  }

  /** no machine bound or tombstoned, no live socket, nothing queued and no objectives space */
  private idle(now: number): boolean {
    if (this.deps.sockets().some((s) => !this.gone.has(s.conn.id))) return false
    return (
      !one<{ busy: number }>(
        this.deps.sql,
        `SELECT EXISTS (SELECT 1 FROM machines) OR EXISTS (SELECT 1 FROM machine_tombstones) OR EXISTS (SELECT 1 FROM deliveries WHERE acked_at IS NULL AND expires_at > ?) AS busy`,
        now,
      )!.busy && !this.holdsObjectives()
    )
  }

  /** whether the account keeps objectives, which are its records and never idle */
  private holdsObjectives(): boolean {
    const table = one<{ n: number }>(this.deps.sql, `SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'table' AND name = 'obj_spaces'`)!.n
    return table > 0 && one<{ held: number }>(this.deps.sql, `SELECT EXISTS (SELECT 1 FROM obj_spaces) AS held`)!.held === 1
  }

  // dispatch

  private get relay(): FederatedCore {
    if (!this.core) throw new Error("RelayHub.init was not called")
    return this.core
  }

  private async handle(socket: HubSocket, request: Request): Promise<object | null> {
    const id = request.id ?? null
    const method = String(request.method)
    let code = "ok"
    try {
      this.refuseDenied(socket)
      this.spend(socket, method, request.params)
      const result = await this.dispatch(socket, method, object(request.params, "params"))
      return request.id === undefined ? null : { jsonrpc: "2.0", id, result }
    } catch (error) {
      code = error instanceof RelayError ? error.code : "internal"
      if (code === "internal") this.deps.log?.("relay_internal_error", { account: this.account, method, error: error instanceof Error ? error.name : "error" })
      return request.id === undefined ? null : { jsonrpc: "2.0", id, error: rpcError(error) }
    } finally {
      if (this.core && this.deps.objectives !== false) this.afterCommit(method, () => this.objFlush())
      this.afterCommit(method, () => this.deps.log?.("relay_action", { account: this.account, machine: socket.conn.machine, method, code }))
    }
  }

  /**
   * one call from the token's bucket for the connection's role (a bridge, or a bridge hello, has its own, larger one)
   * and from the account's; acks (one token per seq) and rejects spend from separate ack buckets of the token and the
   * account instead, so they never starve calls, and an activity event is refused once either call bucket is below a
   * quarter, so sends keep the rest
   */
  private spend(socket: HubSocket, method: string, params: unknown): void {
    const conn = socket.conn
    const now = this.now()
    if ((method === "ack" && (conn.role === "client" || conn.role === "bridge")) || (method === "reject" && conn.role === "bridge")) {
      const seqs = (params as Params | null)?.seqs
      const cost = method === "ack" && Array.isArray(seqs) ? Math.min(Math.max(seqs.length, 1), LIMITS.inboxPage) : 1
      const token = this.bucket(`${conn.grant.tokenId}:ack`, this.limits.acksPerMinute, now)
      const account = this.bucket("account:ack", this.limits.accountAcksPerMinute, now)
      for (const [b, scope] of [
        [token, "a token"],
        [account, "an account"],
      ] as const) {
        if (b.tokens < cost)
          throw new RelayError("rate_limited", `at most ${b.rate} acked seqs per minute on ${scope}`, Math.max(1, Math.ceil(((cost - b.tokens) * 60) / b.rate)))
      }
      token.tokens -= cost
      account.tokens -= cost
      return
    }
    const bridge = conn.role === "bridge" || (conn.role === "new" && method === "hello" && (params as Params | null)?.bridge === true)
    const rate = bridge ? this.limits.bridgeCallsPerMinute : this.limits.callsPerMinute
    const bucket = this.bucket(`${conn.grant.tokenId}:${bridge ? "bridge" : "client"}`, rate, now)
    const account = this.bucket("account", this.limits.accountCallsPerMinute, now)
    if (method === "event") {
      for (const b of [bucket, account]) {
        if (b.tokens < b.rate / 4)
          throw new RelayError(
            "rate_limited",
            "activity events wait while the token or the account is near its call limit",
            Math.max(1, Math.ceil(((b.rate / 4 - b.tokens) * 60) / b.rate)),
          )
      }
    }
    if (bucket.tokens < 1) {
      if (++bucket.refused >= rate) {
        socket.close(1013, "rate limited")
        this.closed(socket)
      }
      throw new RelayError(
        "rate_limited",
        `at most ${rate} ${bridge ? "bridge " : ""}calls per minute on a token`,
        Math.max(1, Math.ceil(((1 - bucket.tokens) * 60) / rate)),
      )
    }
    if (account.tokens < 1) {
      throw new RelayError(
        "rate_limited",
        `at most ${this.limits.accountCallsPerMinute} calls per minute on an account`,
        Math.max(1, Math.ceil(((1 - account.tokens) * 60) / account.rate)),
      )
    }
    bucket.tokens -= 1
    bucket.refused = 0
    account.tokens -= 1
  }

  private bucket(key: string, rate: number, now: number): { rate: number; tokens: number; at: number; refused: number } {
    if (rate === Number.POSITIVE_INFINITY) return { rate, tokens: rate, at: now, refused: 0 }
    const bucket = this.buckets.get(key) ?? { rate, tokens: rate, at: now, refused: 0 }
    bucket.tokens = Math.min(rate, bucket.tokens + ((now - bucket.at) * rate) / 60_000)
    bucket.at = now
    this.buckets.set(key, bucket)
    return bucket
  }

  private async dispatch(socket: HubSocket, method: string, params: Params): Promise<unknown> {
    if (this.gone.has(socket.conn.id)) throw new RelayError("unauthorized", "this connection is closed")
    if (method === "hello") return this.hello(socket, params)
    if (method === "obj_chat_sync" && socket.conn.role !== "bridge") throw new RelayError("method_not_found", "no method obj_chat_sync")
    if (socket.conn.role === "new") throw new RelayError("unauthorized", "call hello first")
    if (socket.conn.role === "bridge") return this.bridgeMethod(socket, method, params)
    const objRead = method.startsWith("obj_") && method !== "obj_forward" && this.deps.objectives !== false
    if (socket.conn.role === "observer" && !OBSERVER_METHODS.has(method) && !objRead) {
      if (CLIENT_METHODS.has(method)) throw new RelayError("unauthorized", "this connection only observes: say hello as an agent or the human")
      throw new RelayError("method_not_found", `no method ${method}`)
    }
    return this.clientMethod(socket, method, params)
  }

  private hello(socket: HubSocket, params: Params): unknown {
    const core = this.relay
    const conn = socket.conn
    if (conn.role !== "new") throw new RelayError("invalid_params", "hello was already called on this connection")
    if (params.protocol !== PROTOCOL) throw new RelayError("invalid_params", `this relay speaks ${PROTOCOL}`)
    if (params.transient !== undefined)
      throw new RelayError("invalid_params", "the hub takes no hook connections: hooks report to the local broker, which bridges them")
    serverFields(params)
    const observe = params.observe === true
    const named = params.machine
    if (
      (!observe || named !== undefined) &&
      (typeof named !== "string" || !MACHINE_NAME.test(named) || named === "me" || named === "local" || named === this.account)
    ) {
      throw new RelayError("invalid_params", "machine is a name of lowercase letters, digits and -, other than me, local and the account handle")
    }
    const bridge = params.bridge === true
    const human = params.human === true
    this.deps.sql.all(`DELETE FROM hub_state WHERE key = 'idle_since'`)
    const info = {
      account: this.account,
      capabilities: [
        ...CAPABILITIES,
        "endpoint_parts",
        ...(this.deps.topics === false ? [] : ["topics"]),
        ...(this.deps.objectives === false ? [] : ["objectives", ...core.objParts()]),
      ],
      server_time: new Date(this.now()).toISOString(),
      limits: wireLimits(
        this.deps.objectives === false
          ? Object.fromEntries(Object.entries({ ...LIMITS, ...this.limits }).filter(([key]) => !(key in OBJ_LIMITS)))
          : { ...LIMITS, ...this.limits },
      ),
    }
    if (observe) {
      if (bridge || human || params.claim !== undefined || params.resume !== undefined)
        throw new RelayError("invalid_params", "an observer hello has no bridge, human, claim or resume")
      conn.role = "observer"
      conn.machine = typeof named === "string" ? named : null
      this.save(socket)
      return { ...info, ...(conn.machine ? { machine: conn.machine } : {}) }
    }
    if (
      [bridge, human, params.claim !== undefined, params.resume !== undefined].filter(Boolean).length > 1 ||
      (params.resume !== undefined && typeof params.resume !== "string")
    )
      throw new RelayError("invalid_params", "a hello names one of bridge, human, claim or resume, and a resume is a token")
    const machine = named as string
    const base = { ...info, machine }
    if (bridge && this.transient.has(socket)) throw new RelayError("invalid_params", "a bridge connects over the WebSocket")
    if (human && typeof params.tty !== "boolean")
      throw new RelayError("invalid_params", "a human hello says whether a terminal is attached (tty: true or false)")

    if (human) {
      if (!fullLogin(conn.grant)) throw new RelayError("unauthorized", "a scoped token acts as an agent: use --as")
      const endpoint = core.claimHuman(params.tty as boolean)
      conn.role = "client"
      conn.machine = machine
      conn.endpoint = endpoint.id
      conn.tty = params.tty as boolean
      this.save(socket)
      this.fleet({ type: "presence", machine, endpoint: endpoint.address, presence: endpoint.presence, harness: endpoint.harness, labels: endpoint.labels })
      return { ...base, endpoint, preamble: PREAMBLE }
    }

    const claimed = object(params.claim, "claim")
    const claim = (conn.grant.labels ? { ...claimed, labels: grantLabels(conn.grant, claimed.labels) } : claimed) as Claim
    const held = this.bindable(machine, conn.grant)

    if (bridge) {
      if (params.yield === true && this.liveBridge(machine, conn.id)) throw new RelayError("unavailable", `a newer bridge for machine ${machine} is connected`)
      if (!this.admitHandshake(conn.id, machine)) {
        this.turnAway(socket, this.handshakeNotice())
        throw new RelayError("unavailable", "the hub is busy linking other bridges; wait for the rollout notice")
      }
      const chats = params.objectives === true && info.capabilities.includes("objectives.chat")
      const chatSources = chats && params.chat_sources === true
      const binding = core.identityTransaction(() => {
        const droppingTopics = params.topics !== true && this.topicMachine(machine)
        this.bind(machine, conn.grant, "bridge", held)
        if (!held) this.recordBinding(machine, "bridge")
        core.adoptClaimed(machine)
        core.record("bridge", null, machine, { machine })
        this.deps.sql.all(`DELETE FROM hub_chat_sources WHERE machine = ?`, machine)
        const current = one<{ grant_binding: string }>(
          this.deps.sql,
          `UPDATE machines SET topics = ?, objectives = ?, chat_sources = ? WHERE name = ? RETURNING grant_binding`,
          params.topics === true ? 1 : 0,
          params.objectives === true ? 1 : 0,
          chatSources ? conn.id : null,
          machine,
        )!
        if (droppingTopics) {
          const { deliveries, subscriptions } = core.dropTopicMail(machine)
          if (deliveries || subscriptions) core.record("topic_mail_dropped", null, machine, { machine, deliveries, subscriptions })
        }
        return current.grant_binding
      })
      conn.role = "bridge"
      conn.machine = machine
      this.save(socket)
      for (const other of [...this.deps.sockets()]) {
        if (other.conn.id === conn.id || other.conn.role !== "bridge" || other.conn.machine !== machine) continue
        other.close(4000, "replaced by a newer bridge for this machine")
        this.release(other, true)
      }
      conn.chatSync = chats && params.chat_sync === true
      conn.chatSources = chatSources
      this.syncs.forget(machine)
      conn.parts = params.parts === true
      if (params.objectives === true && this.deps.objectives !== false) conn.grantBinding = binding
      this.save(socket)
      if (conn.chatSources) this.chatLinks.set(conn.id, conn)
      const views = core.remoteViews({ except: machine, reachable: true })
      const { endpoints, follow } = conn.parts ? this.helloParts(views) : { endpoints: views, follow: new Map<string, RemoteView[]>() }
      if (follow.size)
        this.followUps.set(
          socket,
          [...follow].flatMap(([name, rows]) => this.endpointFrames({ machine: name, endpoints: rows, full: true }, this.ownBy(name, socket))),
        )
      return {
        ...base,
        endpoints,
        ...(follow.size ? { follow: [...follow.keys()] } : {}),
        others: this.othersOf(conn.grant, machine),
        ...(conn.chatSync ? { chat_sync: true } : {}),
        ...(conn.chatSources ? { chat_sources: true } : {}),
        ...(this.deps.transaction && conn.grantBinding ? { grant_maps: { version: 1, binding: conn.grantBinding } } : {}),
      }
    }

    if (one<{ kind: string }>(this.deps.sql, `SELECT kind FROM machines WHERE name = ?`, machine)?.kind === "bridge") {
      throw new RelayError(
        "invalid_params",
        `machine ${machine} is linked through its broker's bridge; run the command there without --cloud, or pick another --machine`,
      )
    }
    const { endpoint, token } = core.identityTransaction(() => {
      this.bind(machine, conn.grant, "client", held)
      const result =
        typeof params.resume === "string"
          ? { endpoint: core.resumeOn(machine, params.resume, conn.grant.labels ? (own) => grantLabels(conn.grant, own) : undefined), token: undefined }
          : core.claimOn(machine, claim, "account")
      if (!held) this.recordBinding(machine, "client")
      return result
    })
    conn.grantBinding = this.binding(machine)
    conn.role = "client"
    conn.machine = machine
    conn.endpoint = endpoint.id
    this.save(socket)
    this.fleet({ type: "presence", machine, endpoint: endpoint.address, presence: endpoint.presence, harness: endpoint.harness, labels: endpoint.labels })
    this.announceEndpoint(endpoint.id)
    return { ...base, endpoint, ...(token ? { token } : {}), preamble: PREAMBLE }
  }

  /** refuses a machine bound to another token, a revoked token's machine to anyone but its member or an admin, or one past the machine cap; returns whether this token already holds it */
  private bindable(machine: string, grant: HubGrant): boolean {
    const bound = one<{ token_id: string }>(this.deps.sql, `SELECT token_id FROM machines WHERE name = ?`, machine)
    if (bound && bound.token_id !== grant.tokenId) {
      this.relay.record("refuse", null, machine, { code: "unauthorized", machine })
      throw new RelayError("unauthorized", `machine ${machine} is bound to another token; release it with ${CLI_NAME} machines rm ${machine}`)
    }
    if (bound) return true
    const tomb = one<{ actor_id: string | null }>(this.deps.sql, `SELECT actor_id FROM machine_tombstones WHERE name = ?`, machine)
    if (tomb && !fullOf(grant, tomb.actor_id) && !accountAdmin(grant)) {
      this.relay.record("refuse", null, machine, { code: "unauthorized", machine })
      throw new RelayError(
        "unauthorized",
        `machine ${machine} was unbound when its token was revoked; a full login of the same member (or an org owner or admin) can take it back, or ${CLI_NAME} machines rm ${machine} drops its queued messages`,
      )
    }
    const count = one<{ n: number }>(this.deps.sql, `SELECT COUNT(*) AS n FROM machines`)!.n
    if (count >= this.limits.machines)
      throw new RelayError("too_large", `at most ${this.limits.machines} machines per account; release one with ${CLI_NAME} machines rm`)
    return false
  }

  private binding(machine: string): string {
    return one<{ grant_binding: string }>(this.deps.sql, "SELECT grant_binding FROM machines WHERE name = ?", machine)!.grant_binding
  }

  /** A direct claim and its machine binding commit together. */
  private bind(machine: string, grant: HubGrant, kind: "bridge" | "client", held: boolean): void {
    if (!this.deps.objDirectory && this.deps.objectives !== false) this.memberCaller(grant.actorId, grant.role, true)
    const same = held && one(this.deps.sql, "SELECT 1 FROM machines WHERE name = ? AND actor_id IS ? AND user_id IS ?", machine, grant.actorId, grant.userId)
    this.relay.changeBindings(same ? [] : [machine], () => this.writeBinding(machine, grant, kind, held))
  }

  private writeBinding(machine: string, grant: HubGrant, kind: "bridge" | "client", held: boolean): void {
    const now = this.now()
    if (held) {
      this.deps.sql.all(
        `UPDATE machines SET grant_binding = CASE WHEN actor_id IS ? AND user_id IS ? AND grant_binding IS NOT NULL THEN grant_binding ELSE ? END,
         last_seen = ?, user_id = ?, actor_id = ?, kind = CASE WHEN kind = 'bridge' THEN 'bridge' ELSE ? END WHERE name = ?`,
        grant.actorId,
        grant.userId,
        `b_${randomHex(16)}`,
        now,
        grant.userId,
        grant.actorId,
        kind,
        machine,
      )
      return
    }
    this.deps.sql.all(
      `INSERT INTO machines (name, token_id, user_id, actor_id, kind, created_at, last_seen, grant_binding) VALUES (?, ?, ?, ?, ?, ?, ?, ?)`,
      machine,
      grant.tokenId,
      grant.userId,
      grant.actorId,
      kind,
      now,
      now,
      `b_${randomHex(16)}`,
    )
    this.deps.sql.all(`DELETE FROM machine_tombstones WHERE name = ?`, machine)
    this.deps.sql.all(`DELETE FROM hub_state WHERE key = 'idle_since'`)
  }

  private recordBinding(machine: string, kind: "bridge" | "client"): void {
    this.relay.record("machine_bind", null, machine, { machine, kind })
    this.deps.log?.("relay_action", { account: this.account, machine, method: "machine_bind", code: "ok" })
  }

  private async clientMethod(socket: HubSocket, method: string, params: Params): Promise<unknown> {
    const core = this.relay
    const conn = socket.conn
    const me = conn.endpoint
    if (me) core.touch(me, TOUCH_MS)
    switch (method) {
      case "list":
        if (params.contacts === true) return { contacts: await this.contactList() }
        return { endpoints: core.list(listFilters(params)) }
      case "snapshot":
        return core.snapshot({
          all: params.all === true,
          historic: params.historic === true,
          activity: typeof params.activity === "number" ? params.activity : undefined,
        })
      case "watch":
        conn.watching = true
        this.save(socket)
        return core.snapshot({ activity: 20 })
      case "log": {
        // no hosted connection is a verified human at a terminal: judge rows lose their reason and kinds (the dashboard shows them)
        const audited = core.log({ since: params.since as number | undefined, limit: params.limit as number | undefined })
        return {
          rows: (me ? core.topicRowsFor(me, audited) : audited).map((row) =>
            row.event.startsWith("judge_") ? { ...row, detail: judgeDetailForAgents(row.detail) } : row,
          ),
        }
      }
      case "topics":
        if (!me && this.deps.topics !== false) return core.topics(null, { topic: params.topic })
        break
      case "machines":
        return { machines: this.machineList() }
      case "machines_rm":
        return this.releaseMachine(socket, params.name)
    }
    if (method.startsWith("obj_") && this.deps.objectives !== false && method !== "obj_forward") {
      if (method === "obj_watch") throw new RelayError("method_not_found", "a hub client follows objectives on the dashboard event stream")
      this.checkBinding(socket)
      const human = !me || core.whoami(me).kind === "human"
      const caller: ObjCaller = human
        ? this.memberCaller(conn.grant.actorId, conn.grant.role, !me || !fullLogin(conn.grant))
        : { principal: me!, kind: "agent", steward: false }
      return this.objCall(caller, method, params, me ?? core.humanId(), false, this.waitCapS(socket), this.objSession(socket, me ?? core.humanId()))
    }
    if (!me) throw new RelayError("unauthorized", "this connection has no endpoint")
    switch (method) {
      case "title": {
        const view = core.title(me, params.text)
        this.announceEndpoint(me)
        return view
      }
      case "receipts":
        return core.receipts(me, params.id)
      case "message": {
        this.checkBinding(socket)
        const read = () => core.delivered(me, params.id) ?? (params.member === true ? core.threadMessage(me, params.id) : null)
        let message = read()
        if (this.deps.objDirectory && message && core.isObjectiveMessage(message)) {
          await this.objListMembers()
          this.checkBinding(socket)
          message = read()
        }
        return { message: message && core.canReceiveObjective(me, message) ? message : null }
      }
      case "peers":
        return { peers: core.peers(me, { unverified: true, all: params.all === true, historic: params.historic === true }) }
      case "leave": {
        const left = core.leaveOn(me)
        core.disconnect(me)
        conn.endpoint = null
        this.save(socket)
        this.announceEndpoint(me)
        return core.whoami(left.id)
      }
      case "whoami":
        return core.whoami(me)
      case "send":
      case "ask": {
        serverFields(params)
        noTopic(params.to)
        const send = { ...(params as unknown as SendParams) }
        delete (send as Params).wait_s
        if (method === "ask") send.kind = "request"
        const origin = conn.tty === undefined ? {} : { tty: conn.tty }
        const gate = this.judgeGate(send.client_id)
        const result = gate
          ? await gate.send(me, send, { ...origin, machine: conn.machine }, this.deliverJudged)
          : this.deliverOn(conn.machine, me, send, origin)
        if (method === "send" || result.held) return result
        return this.awaitReply(socket, me, result.id, this.waitMs(socket, params.wait_s), result)
      }
      case "ask_wait": {
        if (typeof params.id !== "string") throw new RelayError("invalid_params", "id is the request's message id")
        return this.awaitReply(socket, me, params.id, this.waitMs(socket, params.wait_s))
      }
      case "topic_create":
      case "topic_add":
      case "topic_open":
      case "topic_rm":
      case "topics":
      case "subscribe":
      case "unsubscribe":
      case "mute":
      case "publish":
        if (this.deps.topics === false) break
        return this.topicCall(
          conn.machine,
          me,
          method,
          params,
          conn.tty === undefined ? {} : { tty: conn.tty },
          false,
          () =>
            core.whoami(me).kind === "human"
              ? this.memberCaller(conn.grant.actorId, conn.grant.role, !fullLogin(conn.grant))
              : { principal: me, kind: "agent", steward: false },
          this.objSession(socket, me),
        )
      case "inbox": {
        const query = { after: params.after as number | undefined, limit: params.limit as number | undefined }
        const deadline = Date.now() + this.waitMs(socket, params.wait_s)
        const read = async () => {
          this.checkBinding(socket)
          const messages: Envelope[] = []
          let after = query.after
          let listed = !this.deps.objDirectory
          do {
            const page = core.inbox(me, { ...query, after })
            if (!page.length) break
            if (!listed && page.some((m) => core.isObjectiveMessage(m))) {
              await this.objListMembers()
              this.checkBinding(socket)
              listed = true
              continue
            }
            after = page.at(-1)!.seq
            messages.push(...page.filter((m) => core.canReceiveObjective(me, m)))
          } while (!messages.length)
          return messages
        }
        let messages = await read()
        while (!messages.length && !this.gone.has(conn.id) && Date.now() < deadline) {
          await this.waitFor(me, deadline - Date.now(), socket)
          if (this.gone.has(conn.id)) break
          messages = await read()
        }
        return { messages, next: messages.length ? messages[messages.length - 1]!.seq : (query.after ?? 0) }
      }
      case "ack":
        return { acked: core.ack(me, params.seqs) }
      case "status": {
        core.status(me, params.state, params.note)
        const view = core.whoami(me)
        this.fleet({ type: "status", machine: conn.machine, endpoint: view.address, status: view.status })
        this.announceEndpoint(me)
        return view
      }
      case "event": {
        const row = core.event(me, params)
        this.fleet({ type: "activity", machine: conn.machine, ...row })
        return row
      }
    }
    throw new RelayError("method_not_found", `no method ${method}`)
  }

  private async bridgeMethod(socket: HubSocket, method: string, params: Params): Promise<unknown> {
    const core = this.relay
    const conn = socket.conn
    const machine = conn.machine!
    this.checkBinding(socket, conn.grantBinding !== undefined)
    switch (method) {
      case "mirror": {
        // Apply holders in frame order, even while the old holder awaits the directory.
        const refresh = this.deps.objDirectory && this.deps.objectives !== false && this.holdsObjectives()
        if (refresh && !conn.grantBinding) this.checkBinding(socket)
        const chatSources = conn.chatSources && conn.grantBinding ? { link: conn.id, binding: conn.grantBinding } : undefined
        if (
          conn.chatSources &&
          (!chatSources || !one(this.deps.sql, `SELECT 1 FROM machines WHERE name = ? AND objectives = 1 AND chat_sources = ?`, machine, conn.id))
        )
          throw new RelayError("unauthorized", "the machine binding is no longer current")
        const sync = syncPart(params.sync)
        const taken = sync ? this.syncs.take(machine, sync) : null
        const full = taken?.closing ?? params.full === true
        const changes = core.mirror(machine, grantViews(conn.grant, params.endpoints), {
          ...(chatSources ? { chatSources } : {}),
          full,
          auth: "account+bridge",
          syncEndpoints: SYNC_ENDPOINTS,
          ...(taken?.seen ? { seen: taken.seen } : {}),
        })
        taken?.commit()
        if (full) this.handshakes.delete(conn.id)
        this.announce(machine, changes, full)
        if (refresh && !this.directoryPending) await this.tryObjDirectory()
        return { changed: changes.length }
      }
      case "forward": {
        const sender = core.remoteEndpoint(machine, params.from)
        const send = { ...object(params.params, "params") }
        noTopic(send.to)
        serverFields(send)
        const asked = params.hop_floor ?? 0
        if (!Number.isInteger(asked) || (asked as number) < 0 || (asked as number) > HOP_FLOOR_MAX)
          throw new RelayError("invalid_params", "hop_floor is a hop count")
        if ([send.to].flat().some((to) => core.foreignAccount(to) !== null)) return this.xsend(sender, send, { tty: params.tty === true, hop: asked as number })
        delete send.attachments
        const floor = Math.min(asked as number, core.rates.hopMax + 1)
        if (floor > 0) core.markReceived(sender, floor - 1)
        const gate = this.judgeGate(send.client_id)
        const origin = { tty: params.tty === true }
        if (gate) return gate.send(sender, send as unknown as SendParams, { ...origin, machine }, this.deliverJudged)
        return this.deliverOn(machine, sender, send as unknown as SendParams, origin)
      }
      case "obj_chat_sync":
        if (this.deps.objectives === false || conn.chatSync !== true || !conn.grantBinding) break
        return this.objChatSync(conn, params)
      case "bridge_grant_map":
        if (this.deps.objectives === false || !this.deps.transaction) break
        return this.bridgeGrantMap(socket, params)
      case "obj_forward": {
        if (this.deps.objectives === false || params.method === "obj_chat_sync") break
        const sender = core.objectiveSender(machine, params.from)
        if (typeof params.method !== "string" || !params.method.startsWith("obj_") || params.method === "obj_forward" || params.method === "obj_watch")
          throw new RelayError("invalid_params", "method is an objectives method")
        return this.objCall(
          this.bridgeObjCaller(conn, machine, sender, params.narrow === true),
          params.method,
          object(params.params, "params"),
          sender,
          false,
          this.waitCapS(socket),
          this.objSession(socket, sender, params.from as string),
        )
      }
      case "topic_forward": {
        if (this.deps.topics === false) break
        const sender = core.remoteEndpoint(machine, params.from)
        if (core.whoami(sender).kind === "human" && !fullLogin(conn.grant))
          throw new RelayError("unauthorized", "a scoped token acts as an agent: its machine's human reaches no topics")
        if (typeof params.method !== "string" || !TOPIC_METHODS.has(params.method)) throw new RelayError("invalid_params", "method is a topic method")
        const asked = params.hop_floor ?? 0
        if (!Number.isInteger(asked) || (asked as number) < 0 || (asked as number) > HOP_FLOOR_MAX)
          throw new RelayError("invalid_params", "hop_floor is a hop count")
        const floor = Math.min(asked as number, core.rates.hopMax + 1)
        if (params.method === "publish" && floor > 0) core.markReceived(sender, floor - 1)
        return this.topicCall(
          machine,
          sender,
          params.method,
          object(params.params, "params"),
          { tty: params.tty === true },
          params.narrow === true,
          () => this.bridgeObjCaller(conn, machine, sender, params.narrow === true),
          this.objSession(socket, sender, params.from as string),
        )
      }
      case "subscribe": {
        const after = params.after ?? 0
        if (!Number.isInteger(after) || (after as number) < 0) throw new RelayError("invalid_params", "after is a seq")
        if (this.deps.crossAccount) core.xsenders(await this.xinbound())
        if (conn.grantBinding) this.checkBinding(socket)
        let listed = !this.deps.objDirectory
        let cursor = 0
        let replayed = 0
        for (;;) {
          const page = core.pending(machine, Math.max(cursor, after as number), 200, cursor)
          if (!listed && page.some((d) => core.isObjectiveMessage(d.message))) {
            await this.objListMembers()
            this.checkBinding(socket)
            listed = true
            continue
          }
          const serves = this.objMachine(machine)
          for (const delivery of page) {
            if ((!serves && delivery.message.obj) || !core.canReceiveObjective(delivery.recipient, delivery.message)) continue
            if (this.gone.has(socket.conn.id)) throw new RelayError("unavailable", "connection closed")
            try {
              socket.send(
                JSON.stringify({ jsonrpc: "2.0", method: "deliver", params: { seq: delivery.seq, endpoint: delivery.endpoint, message: delivery.message } }),
              )
            } catch {
              throw new RelayError("unavailable", "connection closed")
            }
            replayed++
          }
          if (page.length) cursor = page[page.length - 1]!.seq
          if (page.length < 200) break
        }
        conn.subscribed = true
        this.save(socket)
        return { replayed, next: Math.max(cursor, after as number) }
      }
      case "ack":
        return { acked: core.ackOn(machine, params.seqs) }
      case "reject": {
        const { notice } = core.rejectOn(machine, params.seq, params.code)
        if (notice) this.route(notice.seq, notice.endpoint)
        return { rejected: true }
      }
      case "event": {
        const sender = core.remoteEndpoint(machine, params.from)
        core.observe(sender)
        const row = core.event(sender, params)
        this.fleet({ type: "activity", machine, ...row })
        return row
      }
      case "local_events":
        return { recorded: this.localEvents(machine, params.events) }
      case "list":
        if (params.contacts === true) return { contacts: await this.contactList() }
        return { endpoints: core.list(listFilters(params)) }
      case "watch":
        conn.watching = true
        this.save(socket)
        return core.snapshot({ activity: 20 })
      case "machine_wake":
        return this.setMachineWake(machine, params.url, params.secret)
    }
    throw new RelayError("method_not_found", `no method ${method} on a bridge`)
  }

  // other accounts

  /**
   * A bridge's forward to another account's endpoint, writing no row here: shape, the contact, the sender on this account's allowlist,
   * its scope (or the reply grant of the message it answers), the caps, the scrubber, the egress gate, then the peer relay. Anything
   * unresolvable is not_found, as for a missing endpoint.
   */
  private async xsend(
    sender: string,
    send: Params,
    origin: { tty: boolean; hop: number; judged?: boolean; clientId?: string; id?: string },
  ): Promise<SendResult> {
    const core = this.relay
    const link = this.deps.crossAccount
    const targets = [send.to].flat()
    const missing = () => new RelayError("not_found", `no endpoint ${targets.map(String).join(", ")}`)
    if (targets.length !== 1) throw new RelayError("invalid_params", "a message to another account goes to exactly one endpoint: no lists, groups or tree:")
    const target = core.foreignAccount(targets[0])
    if (!target || !link || !this.xcounters || !this.xkey) throw missing()
    if (typeof send.body !== "string") throw new RelayError("invalid_params", "body must be a string")
    const bytes = new TextEncoder().encode(send.body).length
    if (bytes > XLIMITS.bodyBytes) throw new RelayError("too_large", `a message to another account is at most ${XLIMITS.bodyBytes} bytes; this one is ${bytes}`)
    if (send.attachments !== undefined && !(Array.isArray(send.attachments) && !send.attachments.length))
      throw new RelayError("data_class_refused", "attachments stay in this account")
    if (send.data_class === "private") throw new RelayError("data_class_refused", "a private message stays in this account")
    if (send.data_class !== undefined && send.data_class !== "public") throw new RelayError("invalid_params", "data_class must be public or private")
    const kind = (send.kind ?? "message") as MessageKind
    if (!MESSAGE_KINDS.includes(kind)) throw new RelayError("invalid_params", `kind must be one of ${MESSAGE_KINDS.join(", ")}`)
    if (send.reply_to !== undefined && typeof send.reply_to !== "string") throw new RelayError("invalid_params", "reply_to is a message id")
    if (origin.hop > this.limits.hopMax)
      throw new RelayError(
        "loop_guard",
        `this message would be hop ${origin.hop} of a chain across accounts (limit ${this.limits.hopMax}); stop and report to your user`,
      )
    const contact = await link.contactByHandle(target.account)
    if (!contact || contact.dir === "in" || contact.peerHandle !== target.account) throw missing()
    const me = core.xsender(sender)
    if (!me || !allowlisted(contact.allow, me.machine, me.handle, me.depth)) throw missing()
    const address = `${target.account}/${target.machine}/${target.handle || "me"}`
    const replyTo = (send.reply_to as string | undefined) ?? null
    const parent = replyTo ? core.xreceived(me.id, replyTo) : null
    const answered = parent && parent.from_account === contact.peerId ? (JSON.parse(parent.message) as Envelope) : null
    const granted = answered && answered.from.address === address ? parent : null
    if (!granted && !core.crossAdmission(sender, "out", target).ok) throw missing()
    const now = this.now()
    const thread = granted?.thread ?? cleanText(send.thread, "thread", 64) ?? newId("thr", now)
    const hop = Math.max(origin.hop, granted ? answered!.hop + 1 : 0)
    if (hop > this.limits.hopMax)
      throw new RelayError(
        "loop_guard",
        `this message would be hop ${hop} of a chain across accounts (limit ${this.limits.hopMax}); stop and report to your user`,
      )
    this.xcounters.check(contact, me.remote, address, thread)
    const secret = findSecret(send.body)
    if (secret) throw new RelayError("secret_refused", `the message looks like it carries a credential (${secret}); send a reference instead`)
    const ttl = send.ttl_s ?? LIMITS.ttlDefaultS
    if (!Number.isInteger(ttl) || (ttl as number) < 1 || (ttl as number) > LIMITS.ttlMaxS)
      throw new RelayError("invalid_params", `ttl_s must be 1 to ${LIMITS.ttlMaxS}`)
    const self = link.self
    const own = `${self.handle}/${me.machine}/${me.handle || "me"}`
    const human = me.kind === "human" && me.handle === "" && origin.tty
    const from: XEnvelopeFrom = {
      account: self.handle,
      address: human ? `${self.handle}/me` : own,
      human,
      auth: "contact",
      rel: `contact:${self.handle}`,
      machine: me.machine,
      harness: me.harness,
    }
    const id = origin.id ?? newId("msg", now)
    const expiresAt = now + (ttl as number) * 1000
    const declared = declaredLimits(contact.limits)
    const msg: XMessage = {
      id,
      from,
      to: `${target.machine}/${target.handle}`,
      body: send.body,
      kind,
      thread,
      reply_to: replyTo,
      hop,
      client_id: origin.clientId ?? this.deps.hash(`${own}|${address}|${cleanText(send.client_id, "client_id", 128) ?? newId("cid", now)}`),
      created_at: now,
      expires_at: expiresAt,
      ...(granted?.grant ? { reply_grant: granted.grant, reply_grant_expires_at: granted.expires_at } : {}),
      grant: replyGrant(this.deps.hash, this.xkey, id, me.id, contact.peerId, expiresAt),
      ...(declared ? { limits: declared } : {}),
    }
    const verdict: GateVerdict = origin.judged
      ? { verdict: "pass" }
      : await link.gate.egress(msg, { side: "egress", account: self.handle, peer: contact.peerHandle, peer_id: contact.peerId, sender })
    if (verdict.verdict === "refuse") throw gateRefusal(verdict, "egress")
    if (verdict.verdict === "hold") return { id: verdict.hold_id, thread, hop, deliveries: [], held: { hold_id: verdict.hold_id, side: "egress" } }
    if (verdict.verdict === "duplicate") return { id: verdict.hold_id, thread, hop, deliveries: [], duplicate: true }
    if (verdict.verdict === "redact") {
      const result = await this.xsend(sender, { ...send, body: verdict.body }, { ...origin, judged: true })
      const redacted = joinRedacted(verdict.redacted, result.redacted)
      return { ...result, ...(redacted ? { redacted } : {}) }
    }
    this.xcounters.check(contact, me.remote, address, thread)
    const refund = this.xcounters.sent(contact, me.remote, address, thread)
    core.observe(sender)
    let delivered: XDelivered
    try {
      delivered = await link.deliver(contact, msg)
    } catch (error) {
      if (!(error instanceof RelayError) || error.code === "unavailable") refund()
      throw error
    }
    this.afterCommit(
      "xsend",
      () => this.fleet({ type: "message", machine: me.machine, id: delivered.id, thread, kind, from: from.address, to: [address], hop }),
      origin.id,
    )
    return {
      id: delivered.id,
      thread,
      hop,
      deliveries: [{ endpoint: address, address, seq: 0, offline: delivered.state === "queued", last_seen: null }],
      ...(delivered.duplicate ? { duplicate: true } : {}),
      ...(delivered.held ? { held: { hold_id: delivered.held.hold_id, side: "ingress" as const } } : {}),
      ...(delivered.redacted ? { redacted: delivered.redacted } : {}),
    }
  }

  /**
   * A message from the account `fromAccountId`'s relay (the host's internal route, never a client): the contact, the target on this
   * account's allowlist, its scope (or the reply grant), shape, a retry's earlier answer, the scrubber, the ingress gate, then one xinbox
   * row pushed to the target's bridge. Anything unresolvable is not_found, as for a missing endpoint.
   */
  async xreceive(fromAccountId: string, raw: unknown, judged = false, hold?: string): Promise<XDelivered> {
    const core = this.relay
    const link = this.deps.crossAccount
    const msg = parseXMessage(raw)
    const missing = () => new RelayError("not_found", `no endpoint ${link?.self.handle ?? this.account}/${msg.to}`)
    if (!link || !this.xcounters || !this.xkey) throw missing()
    const contact = await link.contactById(fromAccountId)
    if (!contact || contact.dir === "out" || contact.peerId !== fromAccountId || msg.from.account !== contact.peerHandle) throw missing()
    const target = core.xendpoint(msg.to)
    if (!target || !allowlisted(contact.allow, target.machine, target.handle, target.depth)) throw missing()
    const address = `${link.self.handle}/${target.machine}/${target.handle || "me"}`
    const grantExpiry = msg.reply_grant_expires_at
    const granted =
      msg.reply_to !== null &&
      msg.reply_grant !== undefined &&
      grantExpiry !== undefined &&
      grantExpiry > this.now() &&
      sameSecret(msg.reply_grant, replyGrant(this.deps.hash, this.xkey, msg.reply_to, target.id, fromAccountId, grantExpiry))
    const parts = msg.from.address.split("/")
    const peer = {
      account: contact.peerHandle,
      machine: parts.length === 3 ? parts[1]! : (msg.from.machine ?? "me"),
      handle: parts.length === 3 && parts[2] !== "me" ? parts[2]! : "",
    }
    if (!granted && !core.crossAdmission(target.id, "in", peer).ok) throw missing()
    if (!honestSender(msg.from)) throw new RelayError("invalid_params", "the sender is not one its relay may name")
    const bytes = new TextEncoder().encode(msg.body).length
    if (bytes > XLIMITS.bodyBytes) throw new RelayError("too_large", `a message from another account is at most ${XLIMITS.bodyBytes} bytes`)
    if (msg.hop > this.limits.hopMax) throw new RelayError("loop_guard", `hop ${msg.hop} is past the limit across accounts (${this.limits.hopMax})`)
    if (msg.expires_at <= this.now()) throw new RelayError("invalid_params", "the message expired")
    const earlier = core.xduplicate(fromAccountId, msg.client_id)
    if (earlier) return { id: earlier.id, state: earlier.acked ? "delivered" : "queued", duplicate: true }
    const envelope: Envelope = {
      id: msg.id,
      thread: msg.thread,
      reply_to: msg.reply_to,
      kind: msg.kind,
      from: {
        address: msg.from.address,
        endpoint: msg.from.address,
        user: contact.peerHandle,
        auth: "contact",
        ...(msg.from.machine ? { machine: msg.from.machine } : {}),
        claims: { harness: msg.from.harness ?? null, model: null },
        rel: `contact:${contact.peerHandle}`,
        account: contact.peerHandle,
        ...(msg.from.human ? { human: true as const } : {}),
      },
      to: address,
      body: { text: msg.body, mime: "text/markdown" },
      data_class: "public",
      attachments: [],
      hop: msg.hop,
      created_at: new Date(msg.created_at).toISOString(),
      expires_at: new Date(msg.expires_at).toISOString(),
    }
    const message = JSON.stringify(envelope)
    const stored = new TextEncoder().encode(message).length
    this.xadmit(fromAccountId, contact, msg, target, stored)
    const secret = findSecret(msg.body)
    if (secret) throw new RelayError("secret_refused", `the message looks like it carries a credential (${secret})`)
    const verdict: GateVerdict = judged
      ? { verdict: "pass" }
      : await link.gate.ingress(msg, { side: "ingress", account: link.self.handle, peer: contact.peerHandle, peer_id: fromAccountId })
    if (verdict.verdict === "refuse") throw gateRefusal(verdict, "ingress")
    if (verdict.verdict === "hold") return { id: msg.id, state: "queued", held: { hold_id: verdict.hold_id } }
    if (verdict.verdict === "duplicate") return { id: msg.id, state: "delivered", duplicate: true }
    if (verdict.verdict === "redact") return { ...(await this.xreceive(fromAccountId, { ...msg, body: verdict.body }, true)), redacted: verdict.redacted }
    const raced = () => {
      const row = core.xduplicate(fromAccountId, msg.client_id)
      return row ? { id: row.id, state: row.acked ? ("delivered" as const) : ("queued" as const), duplicate: true } : null
    }
    const again = raced()
    if (again) return again
    this.xadmit(fromAccountId, contact, msg, target, stored)
    const seq = core.xinsert({
      id: msg.id,
      from_account: fromAccountId,
      client_id: msg.client_id,
      endpoint: target.id,
      sender: msg.from.address,
      message,
      thread: msg.thread,
      grant: msg.grant ?? null,
      expires_at: msg.expires_at,
      at: this.now(),
    })
    if (seq === null) return raced()!
    const after = (notify: () => void) => this.afterCommit("xreceive", notify, hold)
    after(() => this.stash(stored))
    after(() => core.observe(target.id))
    after(() => this.surface())
    const pushed = this.pushContact(after, fromAccountId, target, seq, envelope)
    after(() =>
      this.fleet({
        type: "message",
        machine: msg.from.machine ?? null,
        id: msg.id,
        thread: msg.thread,
        kind: msg.kind,
        from: msg.from.address,
        to: [address],
        hop: msg.hop,
      }),
    )
    return { id: msg.id, state: pushed ? "delivered" : "queued" }
  }

  private pushContact(after: (notify: () => void) => void, fromAccountId: string, target: XEndpoint, seq: number, envelope: Envelope): boolean {
    let pushed = false
    after(() => {
      for (const socket of this.deps.sockets()) {
        if (socket.conn.role !== "bridge" || !socket.conn.subscribed || socket.conn.machine !== target.machine || this.gone.has(socket.conn.id)) continue
        this.write(socket, { jsonrpc: "2.0", method: "deliver", params: { seq, endpoint: target.remote, message: envelope } })
        pushed = true
      }
    })
    if (!pushed && this.wakeOptions.crossAccount) {
      after(() => {
        const call = this.wakeCall(target.machine)
        this.machineWake(target.machine, target.id, envelope, fromAccountId)
        if (this.wakeCall(target.machine) !== call) this.wakeCounted(fromAccountId, seq, this.now())
      })
    }
    after(() => this.wake(target.id))
    return pushed
  }

  /** a subscription call on a topic of a contact account: checked here, then run by that account's hub as this endpoint */
  private async xtopicCall(me: string, account: string, method: string, params: Params): Promise<unknown> {
    const core = this.relay
    const link = this.deps.crossAccount
    const topic = String(params.topic).trim()
    const missing = () => new RelayError("not_found", `no topic ${topic}`)
    if (method !== "subscribe" && method !== "unsubscribe" && method !== "mute") throw missing()
    if (params.replay !== undefined && params.replay !== false) throw new RelayError("invalid_params", "a topic of another account replays nothing")
    if (method === "mute" && typeof params.muted !== "boolean") throw new RelayError("invalid_params", "muted is true or false")
    if (!link?.topic) throw missing()
    const contact = await link.contactByHandle(account)
    if (!contact || contact.dir === "out" || contact.peerHandle !== account) throw missing()
    const sender = core.xsender(me)
    if (!sender || sender.handle === "" || !allowlisted(contact.allow, sender.machine, sender.handle, sender.depth)) throw missing()
    if (!core.crossAdmission(me, "in", { account, machine: "*", handle: "*" }).ok) throw missing()
    return link.topic(contact, {
      method,
      topic,
      address: `${link.self.handle}/${sender.machine}/${sender.handle}`,
      endpoint: me,
      ...(method === "mute" ? { muted: params.muted as boolean } : {}),
    })
  }

  /** a contact's endpoint calling on one of this account's topics (the host's internal route from that account's hub, never a client) */
  async xtopic(fromAccountId: string, raw: unknown): Promise<unknown> {
    const core = this.relay
    const link = this.deps.crossAccount
    const call = raw as XTopicCall
    const topic = typeof call?.topic === "string" ? call.topic : ""
    const missing = () => new RelayError("not_found", `no topic ${topic}`)
    if (!link || this.deps.topics === false) throw missing()
    const contact = await link.contactById(fromAccountId)
    if (!contact || contact.dir === "in" || contact.peerId !== fromAccountId) throw missing()
    if (typeof call.address !== "string" || typeof call.endpoint !== "string" || !call.endpoint || call.endpoint.length > 128)
      throw new RelayError("invalid_params", "the caller is not valid")
    return core.xtopicSubscription({
      method: call.method,
      topic,
      account: contact.peerHandle,
      peer: call.endpoint,
      address: call.address,
      ...(call.muted !== undefined ? { muted: call.muted } : {}),
    })
  }

  /** a publish's contact subscribers, one call per contact account through the link, folded into the publish's counts */
  private async publishContacts(from: string, result: Published, send: SendParams, hold?: string): Promise<Published> {
    if (!result.contacts?.length || result.duplicate) return result
    const core = this.relay
    const done = { ...result }
    const context = this.afterCommit("publish", () => ({ sender: core.xsender(from), now: this.now() }), hold)
    const sender = context?.sender
    for (const group of result.contacts) {
      const delivered = sender && (await this.afterCommit("publish", () => this.publishContact(sender, context.now, result, send, group), hold))
      if (!delivered) {
        done.refused += group.endpoints.length
        continue
      }
      done.reached += delivered.reached
      done.queued += delivered.queued
      done.refused += delivered.refused
      const { gone } = delivered
      if (Array.isArray(gone)) {
        this.afterCommit(
          "publish",
          () =>
            core.dropContactSubscribers(
              result.topic,
              group.account,
              gone.filter((id) => group.endpoints.includes(id) || group.muted?.includes(id)),
            ),
          hold,
        )
      }
    }
    const key = send.client_id
    if (typeof key === "string") this.afterCommit("publish", () => core.settlePublish(from, key, done), hold)
    return done
  }

  private async publishContact(
    sender: XEndpoint,
    now: number,
    result: Published,
    send: SendParams,
    { account, endpoints, muted }: NonNullable<Published["contacts"]>[number],
  ): Promise<XTopicDelivered | undefined> {
    const link = this.deps.crossAccount
    if (!link?.deliverTopic) return
    const contact = await link.contactByHandle(account)
    if (!contact || contact.dir === "in" || !this.xcounters || !this.xkey) return
    const bytes = new TextEncoder().encode(send.body).length
    if (
      !allowlisted(contact.allow, sender.machine, sender.handle, sender.depth) ||
      bytes > XLIMITS.bodyBytes ||
      send.data_class === "private" ||
      result.hop > this.limits.hopMax
    )
      return
    const own = `${link.self.handle}/${sender.machine}/${sender.handle || "me"}`
    const expiresAt = now + (send.ttl_s ?? LIMITS.ttlDefaultS) * 1000
    const bucket = `${account}|${result.topic}`
    try {
      this.xcounters.check(contact, sender.remote, bucket, result.thread)
    } catch (error) {
      if (!(error instanceof RelayError)) throw error
      return
    }
    const declared = declaredLimits(contact.limits)
    let message: XTopicDelivery["message"] = {
      id: result.id,
      from: {
        account: link.self.handle,
        address: own,
        human: false,
        auth: "contact",
        rel: `contact:${link.self.handle}`,
        machine: sender.machine,
        harness: sender.harness,
      },
      body: send.body ?? "",
      kind: send.kind ?? "message",
      thread: result.thread,
      hop: result.hop,
      client_id: this.deps.hash(`${own}|${result.topic}|${result.id}|${contact.peerId}`),
      created_at: now,
      expires_at: expiresAt,
      grant: replyGrant(this.deps.hash, this.xkey, result.id, sender.id, contact.peerId, expiresAt),
      ...(declared ? { limits: declared } : {}),
    }
    const verdict = await link.gate.egress(
      { ...message, to: "topic/", reply_to: null },
      { side: "egress", account: link.self.handle, peer: contact.peerHandle, peer_id: contact.peerId, sender: sender.id, topic: true },
    )
    if (verdict.verdict === "redact") message = { ...message, body: verdict.body }
    else if (verdict.verdict !== "pass") return
    try {
      this.xcounters.check(contact, sender.remote, bucket, result.thread)
    } catch (error) {
      if (!(error instanceof RelayError)) throw error
      return
    }
    const refund = this.xcounters.sent(contact, sender.remote, bucket, result.thread)
    try {
      return await link.deliverTopic(contact, { topic: result.topic, endpoints, ...(muted?.length ? { probe: muted } : {}), message })
    } catch (error) {
      if (!(error instanceof RelayError) || error.code === "unavailable") refund()
      throw error
    }
  }

  /** one publish from a contact's topic to subscribers of this account (the host's internal route, never a client) */
  async xtopicDeliver(fromAccountId: string, raw: unknown): Promise<XTopicDelivered> {
    const core = this.relay
    const link = this.deps.crossAccount
    const delivery = parseXTopicDelivery(raw)
    const msg = delivery.message
    const all = new Set(delivery.endpoints)
    const none = { reached: 0, queued: 0, refused: all.size }
    if (!link || !this.xcounters || !this.xkey || this.deps.topics === false) return none
    const contact = await link.contactById(fromAccountId)
    if (!contact || contact.dir === "out" || contact.peerId !== fromAccountId || msg.from.account !== contact.peerHandle || !honestSender(msg.from)) return none
    if (!delivery.topic.startsWith(`${contact.peerHandle}/#`)) throw new RelayError("invalid_params", "the topic is not of the sending account")
    if (new TextEncoder().encode(msg.body).length > XLIMITS.bodyBytes || msg.hop > this.limits.hopMax || msg.expires_at <= this.now() || findSecret(msg.body))
      return none
    const parts = msg.from.address.split("/")
    const peer = { account: contact.peerHandle, machine: parts[1] ?? "me", handle: parts[2] ?? "" }
    const envelopeFor = (body: string): Envelope => ({
      id: msg.id,
      thread: msg.thread,
      reply_to: null,
      kind: msg.kind,
      from: {
        address: msg.from.address,
        endpoint: msg.from.address,
        user: contact.peerHandle,
        auth: "contact",
        ...(msg.from.machine ? { machine: msg.from.machine } : {}),
        claims: { harness: msg.from.harness ?? null, model: null },
        rel: `contact:${contact.peerHandle}`,
        account: contact.peerHandle,
      },
      to: delivery.topic,
      body: { text: body, mime: "text/markdown" },
      data_class: "public",
      attachments: [],
      hop: msg.hop,
      created_at: new Date(msg.created_at).toISOString(),
      expires_at: new Date(msg.expires_at).toISOString(),
      via: delivery.topic,
    })
    const gone: string[] = []
    const admitted = (id: string, bytes: number): { target: XEndpoint; clientId: string } | "duplicate" | null => {
      const target = core.xsender(id)
      if (!target && !gone.includes(id)) gone.push(id)
      if (
        !target ||
        !core.topicMember(id) ||
        !allowlisted(contact.allow, target.machine, target.handle, target.depth) ||
        !core.crossAdmission(id, "in", peer).ok
      )
        return null
      const clientId = this.deps.hash(`${msg.client_id}|${id}`)
      if (core.xduplicate(fromAccountId, clientId)) return "duplicate"
      try {
        this.xadmit(fromAccountId, contact, { ...msg, to: `${target.machine}/${target.handle}`, reply_to: null }, target, bytes)
      } catch {
        return null
      }
      return { target, clientId }
    }
    const counts: XTopicDelivered = { reached: 0, queued: 0, refused: 0 }
    const pending: string[] = []
    for (const id of new Set(delivery.probe ?? [])) if (!core.xsender(id) && !gone.includes(id)) gone.push(id)
    const first = new TextEncoder().encode(JSON.stringify(envelopeFor(msg.body))).length
    for (const id of all) {
      const ok = admitted(id, first)
      if (ok === "duplicate") counts.reached++
      else if (ok === null) counts.refused++
      else pending.push(id)
    }
    if (!pending.length) return { ...counts, ...(gone.length ? { gone } : {}) }
    const verdict: GateVerdict = await link.gate.ingress(
      { ...msg, to: "topic/", reply_to: null },
      { side: "ingress", account: link.self.handle, peer: contact.peerHandle, peer_id: fromAccountId, topic: true },
    )
    if (verdict.verdict !== "pass" && verdict.verdict !== "redact")
      return { ...counts, refused: counts.refused + pending.length, ...(gone.length ? { gone } : {}) }
    const body = verdict.verdict === "redact" ? verdict.body : msg.body
    if (new TextEncoder().encode(body).length > XLIMITS.bodyBytes)
      return { ...counts, refused: counts.refused + pending.length, ...(gone.length ? { gone } : {}) }
    const envelope = envelopeFor(body)
    const message = JSON.stringify(envelope)
    const stored = new TextEncoder().encode(message).length
    for (const id of pending) {
      const ok = admitted(id, stored)
      if (ok === "duplicate") {
        counts.reached++
        continue
      }
      if (ok === null) {
        counts.refused++
        continue
      }
      const seq = core.xinsert({
        id: msg.id,
        from_account: fromAccountId,
        client_id: ok.clientId,
        endpoint: id,
        sender: msg.from.address,
        message,
        thread: msg.thread,
        grant: msg.grant ?? null,
        expires_at: msg.expires_at,
        at: this.now(),
      })
      if (seq === null) {
        counts.reached++
        continue
      }
      this.afterCommit("xtopicDeliver", () => this.stash(stored))
      this.afterCommit("xtopicDeliver", () => core.observe(id))
      if (this.pushContact((notify) => this.afterCommit("xtopicDeliver", notify), fromAccountId, ok.target, seq, envelope)) counts.reached++
      else counts.queued++
    }
    this.afterCommit("xtopicDeliver", () => this.surface())
    return { ...counts, ...(gone.length ? { gone } : {}) }
  }

  /** this account's endpoints the account `fromAccountId` may reach under its contact's allowlist: address, harness and presence only */
  async xlist(fromAccountId: string): Promise<XListed[]> {
    const link = this.deps.crossAccount
    if (!link) return []
    const contact = await link.contactById(fromAccountId)
    if (!contact || contact.dir === "out" || contact.peerId !== fromAccountId) return []
    return this.relay
      .xendpoints()
      .filter((e) => allowlisted(contact.allow, e.machine, e.handle, e.depth))
      .map((e) => ({ address: `${link.self.handle}/${e.machine}/${e.handle || "me"}`, harness: e.harness, presence: e.presence }))
  }

  /**
   * throws when one more message from `fromAccountId` would pass a cap of this side: the pair a minute and an hour and the contact a
   * day (the lower of this account's limits for the contact and the sender's declared ones), the thread, the account's stored bytes or
   * the target's unread messages; counted from xinbox itself, so a wake keeps them
   */
  private xadmit(fromAccountId: string, contact: XContact, msg: XMessage, target: XEndpoint, bytes: number): void {
    const core = this.relay
    const now = this.now()
    const { perMinute, perHour, perDay } = xlimits(contact.limits, msg.limits, this.contactCaps())
    const counts = [perMinute, perHour, perDay].some(Number.isFinite)
      ? core.xcounts(fromAccountId, msg.from.address, target.id, dayStart(now))
      : { minute: 0, minuteAt: null, hour: 0, hourAt: null, day: 0 }
    const retry = (since: number | null, ms: number) => Math.max(1, Math.ceil(((since ?? now) + ms - now) / 1000))
    if (counts.minute >= perMinute)
      throw new RelayError("rate_limited", `${perMinute} messages from ${msg.from.address} to ${msg.to} a minute`, retry(counts.minuteAt, 60_000))
    if (counts.hour >= perHour)
      throw new RelayError("rate_limited", `${perHour} messages from ${msg.from.address} to ${msg.to} an hour`, retry(counts.hourAt, 3_600_000))
    if (counts.day >= perDay) throw new RelayError("rate_limited", `${perDay} messages from ${contact.peerHandle} today`, untilTomorrow(now))
    if (core.xthreadCount(target.id, msg.thread) >= this.limits.threadMax)
      throw new RelayError("loop_guard", `thread ${msg.thread} reached ${this.limits.threadMax} messages across accounts`)
    const cap = this.limits.storedBytes
    if (this.storedNow() + bytes > cap) throw new RelayError("inbox_full", `the receiving account's relay holds its cap of ${cap} bytes of messages`)
    const unread = core.xunread(target)
    if (unread >= LIMITS.inboxMax) throw new RelayError("inbox_full", `${msg.to} has ${unread} unread messages`)
  }

  /**
   * deletes the queued messages of every account that is no longer an active contact allowed to message this one, after the
   * contacts changed; nothing when the contacts cannot be loaded
   */
  async xprune(): Promise<void> {
    if (!this.deps.crossAccount || !this.core) return
    const senders = await this.xinbound()
    if (!senders || !this.core) return
    this.relay.xsenders(senders)
    if (this.relay.xprune(senders)) this.stored = null
  }

  /** the accounts whose messages this account takes now: active contacts with dir in or both; null when they cannot be loaded */
  private async xinbound(): Promise<Set<string> | null> {
    const contacts = await this.deps.crossAccount?.contacts()
    return contacts ? new Set(contacts.filter((contact) => contact.dir !== "out").map((contact) => contact.peerId)) : null
  }

  /** what every contact this account may message lets it reach */
  private async contactList(): Promise<XListed[]> {
    const link = this.deps.crossAccount
    if (!link) return []
    const contacts = ((await link.contacts()) ?? []).filter((contact) => contact.dir !== "in")
    const lists = await Promise.all(
      contacts.map((contact) =>
        link.list(contact).then(
          (list) => ({ contact, list }),
          () => ({ contact, list: [] as XListed[] }),
        ),
      ),
    )
    return lists.flatMap(({ contact, list }) =>
      list
        .filter((e) => typeof e?.address === "string" && e.address.startsWith(`${contact.peerHandle}/`))
        .map((e) => ({
          address: e.address,
          harness: typeof e.harness === "string" ? e.harness : null,
          presence: typeof e.presence === "string" ? e.presence : "offline",
        })),
    )
  }

  // judge

  private judgeGate(clientId?: unknown): JudgeGate | null {
    return this.judgeConfig || typeof clientId === "string" ? this.reviewGate() : null
  }

  private reviewGate(): JudgeGate | null {
    if (this.gate !== undefined) return this.gate
    if (!this.judgeConfig && !one(this.deps.sql, "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'judge_holds'")) {
      this.gate = null
      return null
    }
    const hub = this
    const options = this.judgeConfig?.options
    const gate = new JudgeGate({
      sql: this.deps.sql,
      get core() {
        return hub.relay
      },
      now: this.now,
      env: options?.env ?? {},
      client: options?.client,
      limits: {
        endpointPerMinute: this.limits.pairPerMinute,
        endpointPerHour: this.limits.pairPerHour,
        treePerMinute: this.limits.treePerMinute,
        treePerHour: this.limits.treePerHour,
        ...options?.limits,
      },
      log: (line) => this.deps.log?.("relay_judge", { account: this.account, line }),
      wake: (endpoint) => this.wake(endpoint),
      notice: (endpoint, text, hold) => this.xnotice(endpoint, text, hold),
      afterRelease: (notify, hold) => this.afterCommit("holdRelease", notify, hold),
      within: (origin, fn) => this.relay.within(origin.machine ?? null, fn),
      expired: (id) => this.objHoldDropped(id),
    })
    gate.configure(this.judgeConfig?.policy)
    this.gate = gate
    return gate
  }

  private judged(): JudgeGate {
    const gate = this.reviewGate()
    if (!gate) throw new RelayError("not_found", "this relay has no judge")
    return gate
  }

  private deliverOn(machine: string | null, from: string, send: SendParams, origin: Origin): SendResult {
    const core = this.relay
    return this.storeMessage(from, send, origin.obj?.comment ? "obj_ask" : "send", origin.release?.id, () =>
      core.within(machine, () => core.send(from, send, origin.obj ? { ...origin, objectives: true } : origin)),
    )
  }

  private readonly deliverJudged: Deliver = async (from, send, { machine, objHolder, objHold, ...origin }) => {
    const check =
      origin.obj || objHolder
        ? () => this.relay.checkObjectiveHolder(send.to, objHolder, origin.obj?.to, objHold?.createdAt)
        : objHold && legacyObjectiveHold(send)
          ? () => this.relay.checkLegacyHold(send.to, machine ?? null, objHold.createdAt)
          : null
    if (check) {
      // The holder check writes the audit row. Commit it with the refusal and notice.
      const seq = this.tx(() => {
        if (readObjectiveHold(check)) return
        objHold?.drop()
        const held = origin.release?.id ? ` held for review as ${origin.release.id}` : ""
        return this.relay.judgeNoticeTo(from, `relay: your message${held} was not delivered because the objectives recipient changed`)
      })
      if (seq !== undefined) {
        this.afterCommit("judge_notice", () => this.route(seq, from), origin.release?.id)
        throw new ObjectiveHolderChanged()
      }
    }
    return isTopicAddress(send.to)
      ? ((await this.publishContacts(from, this.publishOn(machine ?? null, from, send, origin), send, origin.release?.id)) as unknown as SendResult)
      : this.deliverOn(machine ?? null, from, send, origin)
  }

  /** a publish to a topic of this account: one stored message, a delivery to each subscriber routed to its machine */
  private publishOn(machine: string | null, from: string, send: SendParams, origin: Origin, admit?: (to: string) => boolean): Published {
    const core = this.relay
    return this.storeMessage(from, send, "publish", origin.release?.id, () => core.within(machine, () => core.publish(from, send, origin, admit)))
  }

  /** an account member as an objectives caller (SPEC 21.1): owners and admins are stewards; a scoped session only reads */
  private memberCaller(actorId: string | null, role: HubRole | null, readOnly: boolean, name?: string): ObjCaller {
    const principal = `mb_${actorId ?? "0"}`
    const core = this.relay
    if (actorId === "0" || (actorId === null && (role !== null || this.deps.objDirectory))) throw new RelayError("unauthorized", "unknown account member")
    if (this.deps.objDirectory) return { ...this.dashCaller(principal, null), ...(readOnly ? { readOnly: true } : {}) }
    const known = core.memberRole(principal)
    const effective = role ?? (known === undefined ? (actorId === null ? "owner" : null) : known)
    if (name !== undefined || known === undefined || (role !== null && role !== known))
      core.noteMember({ id: principal, name: name ?? core.objPrincipal(principal)?.name ?? principal, role: effective })
    return { principal, kind: "member", steward: effective === "owner" || effective === "admin", ...(readOnly ? { readOnly: true } : {}) }
  }

  private currentBinding({ grant, role, machine, grantBinding }: HubConn): boolean {
    return !!one(
      this.deps.sql,
      `SELECT 1 FROM machines WHERE name = ? AND token_id = ? AND actor_id IS ? AND user_id IS ?
      AND (? IS NULL OR grant_binding = ?) AND (? <> 'bridge' OR kind = 'bridge')`,
      machine,
      grant.tokenId,
      grant.actorId,
      grant.userId,
      grantBinding ?? null,
      grantBinding ?? null,
      role,
    )
  }

  private checkBinding(socket: HubSocket, expiry = true): void {
    const { id, grant, role } = socket.conn
    if (this.gone.has(id) || role === "new") throw new RelayError("unauthorized", "connection ended")
    if (role === "bridge" && !this.deps.sockets().some((s) => s.conn.id === id)) throw new RelayError("unauthorized", "the bridge was replaced")
    if (this.boundMachine(socket.conn) && !this.currentBinding(socket.conn)) throw new RelayError("unauthorized", "the machine binding changed")
    if (expiry && grant.expiresAt <= this.now()) {
      this.kick(socket, GRANT_EXPIRED, 4001)
      throw new RelayError("unavailable", GRANT_EXPIRED)
    }
  }

  private objSession(socket: HubSocket, sender: string, handle?: string): () => void {
    const current = () =>
      one<{ incarnation: string | null; token_hash: string | null }>(this.deps.sql, "SELECT incarnation, token_hash FROM endpoints WHERE id = ?", sender)
    const before = current()
    return () => {
      this.checkBinding(socket)
      const now = current()
      if (
        !now ||
        now.incarnation !== before?.incarnation ||
        now.token_hash !== before.token_hash ||
        (handle !== undefined && this.relay.objectiveSender(socket.conn.machine!, handle) !== sender)
      )
        throw new RelayError("unauthorized", "the endpoint changed")
    }
  }

  /**
   * one `obj_*` call as a caller the hub authenticated; an ask or a chat turn is then sent through the hub's ordinary send path from `from`
   * (the caller's endpoint, or the account human for a member), and its deliveries, events and chats go out
   */
  async objCall(
    caller: ObjCaller,
    method: string,
    params: Params,
    from: string,
    listed = false,
    waitCapS: number = this.limits.httpWaitS,
    validate?: () => void,
  ): Promise<unknown> {
    const core = this.relay
    if (method === "obj_batch" && Array.isArray(params.ops) && params.ops.some((op) => op?.method === "obj_chat_sync"))
      throw new RelayError("method_not_found", "obj_chat_sync is a bridge method")
    if (!listed) await this.objListMembers()
    validate?.()
    caller = this.stillCaller(caller)
    const { home: _, wait_s: wait, ...local } = params
    const sends = method === "obj_ask" || method === "obj_chat_send"
    const sending = sends && typeof params.client_id === "string" ? `${caller.principal}\u0000${params.client_id}` : null
    if (sending !== null && this.objSending.has(sending)) throw new RelayError("unavailable", "a call with this client_id is still being sent: retry", 1)
    let result = core.objCallAs(caller, method, local) as Record<string, unknown>
    if (sends) {
      if (result.duplicate) {
        const { duplicate: _d, send: _s, ...cached } = result
        result = cached
      } else {
        if (sending !== null) this.objSending.add(sending)
        try {
          result = await this.objSend(method, result, from, params.chat)
        } catch (error) {
          core.objectives.idemStore(caller.principal, params.client_id, null)
          throw error
        } finally {
          if (sending !== null) this.objSending.delete(sending)
        }
        core.objectives.idemStore(caller.principal, params.client_id, method === "obj_ask" && result.error === "unavailable" ? null : result)
      }
    }
    if (method === "obj_ask" && typeof result.message === "string") this.afterCommit(method, () => this.objFlush())
    else this.objFlush()
    if (caller.kind === "member" && (method === "obj_inbox_mark" || method === "obj_batch")) {
      try {
        this.deps.objDashboard?.(
          { type: "obj_inbox", at: new Date(this.now()).toISOString(), unread: this.objUnread(caller.principal) },
          (m) => m.member === caller.principal && !!core.objPrincipal(m.member),
        )
      } catch (error) {
        this.deps.log?.("relay_obj_dashboard_failed", { account: this.account, type: "obj_inbox", error: error instanceof Error ? error.name : "error" })
      }
    }
    const waitMs = Math.min(Number(wait ?? 0) || 0, waitCapS) * 1000
    if (waitMs > 0 && method === "obj_ask" && result.pending) {
      const until = Date.now() + waitMs
      for (;;) {
        await new Promise((r) => setTimeout(r, Math.max(0, Math.min(until - Date.now(), 250))))
        await this.objListMembers()
        validate?.()
        const answer = core.objectives.askAnswer(this.stillCaller(caller), (result.ask as { id: string }).id)
        if (answer) return { ...result, answer, pending: false }
        if (Date.now() >= until) break
      }
    }
    if (waitMs > 0 && method === "obj_chat_messages" && !(result.messages as unknown[]).length) {
      const until = Date.now() + waitMs
      for (;;) {
        await new Promise((r) => setTimeout(r, Math.max(0, Math.min(until - Date.now(), 250))))
        await this.objListMembers()
        validate?.()
        const again = core.objCallAs(this.stillCaller(caller), method, local) as { messages: unknown[]; state: string }
        if (again.messages.length || again.state === "ended" || again.state === "failed" || Date.now() >= until) return again
      }
    }
    return result
  }

  /** Maintenance can use the last directory. Hold publication until a complete read succeeds. */
  private async tryObjDirectory(): Promise<boolean> {
    try {
      await this.objListMembers(false)
      return true
    } catch {
      this.deps.log?.("relay_obj_directory_unavailable", { account: this.account })
      return false
    }
  }

  private async objListMembers(retry = true): Promise<void> {
    if (!this.deps.objDirectory) return
    this.directoryPending ??= this.readDirectory(this.deps.objDirectory, ++this.directoryRead)
    const pending = this.directoryPending
    const revision = this.directoryRead
    try {
      await pending
    } finally {
      if (this.directoryPending === pending) {
        this.directoryPending = null
        this.objFlush()
      }
    }
    if (this.directoryUnavailable) throw new RelayError("unavailable", "objectives directory unavailable")
    if (this.directoryApplied < revision) {
      if (!retry) throw new RelayError("unavailable", "stale objectives directory")
      return this.objListMembers(false)
    }
  }

  private async readDirectory(read: NonNullable<HubDeps["objDirectory"]>, revision: number): Promise<void> {
    const maxWaitMs = 10_000
    const timeoutMs = Math.min(this.deps.objDirectoryTimeoutMs ?? maxWaitMs, maxWaitMs)
    let timer: ReturnType<typeof setTimeout> | undefined
    try {
      const timeout = new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new Error("directory read timed out")), timeoutMs)
      })
      const members = await Promise.race([read(), timeout])
      if (revision !== this.directoryRead) return
      this.relay.setObjDirectory(members)
      this.directoryApplied = revision
      this.directoryUnavailable = false
    } catch {
      if (revision >= this.directoryApplied) this.directoryUnavailable = true
      throw new RelayError("unavailable", "objectives directory unavailable")
    } finally {
      if (timer !== undefined) clearTimeout(timer)
    }
  }

  /** a waiting caller as it stands now: a member's role read again, and a member whose membership ended, or a retired endpoint, ends the wait */
  private stillCaller(caller: ObjCaller): ObjCaller {
    const core = this.relay
    if (caller.kind !== "member") {
      if (caller.principal === "system") return caller
      if (caller.kind === "agent" && !core.objPrincipal(caller.principal)) throw new RelayError("not_found", "unknown endpoint")
      if (!core.objEndpointLive(caller.principal)) throw new RelayError("unauthorized", "endpoint released")
      return caller
    }
    const role = core.memberRole(caller.principal)
    if (this.deps.objDirectory && (role === undefined || role === MEMBER_ENDED)) throw new RelayError("not_found", "unknown member")
    if (role === MEMBER_ENDED) throw new RelayError("unauthorized", "the member is no longer in the account")
    return role === undefined ? caller : { ...caller, steward: role === "owner" || role === "admin" }
  }

  private async objSend(method: string, result: Record<string, unknown>, from: string, chat: unknown): Promise<Record<string, unknown>> {
    const core = this.relay
    const { send: spec, ...out } = result as {
      send: { to: string; address: string | null; text: string; thread: string; via?: string; obj?: unknown; comment?: string }
    }
    const send = { to: spec.address ?? "", body: spec.text, thread: spec.thread, ...(method === "obj_ask" ? { kind: "request" as const } : {}) } as SendParams
    const gate = this.judgeGate()
    const machine = core.machineOf(from)
    const obj: ObjTag = { via: spec.via ?? null, obj: spec.obj, ...(method === "obj_ask" ? { comment: spec.comment!, to: spec.to } : {}) }
    const go = () =>
      gate
        ? gate.send(from, send, { machine, obj, objHolder: core.objectiveHolder(spec.to) }, this.deliverJudged)
        : this.deliverOn(machine, from, send, { obj })
    if (method === "obj_chat_send") {
      try {
        if (!spec.address) throw new RelayError("not_found", "the chat's endpoint is gone")
        const sent = await go()
        const seq = (out as { seq: number }).seq
        if (sent.held) core.objState(`hold:${sent.held.hold_id}`, JSON.stringify({ chat: String(chat), seq }))
        else core.objectives.chatSent(String(chat), seq)
        return { ...out, id: sent.id }
      } catch (error) {
        core.objectives.chatUnsend(String(chat), (out as { seq: number }).seq)
        throw error
      }
    }
    let sent: SendResult
    try {
      if (!spec.address) throw new RelayError("not_found", "the item's agent is gone")
      sent = await go()
    } catch (error) {
      const code = error instanceof RelayError ? error.code : "unavailable"
      core.objectives.askSent(spec.comment!, { error: code })
      return { ...out, message: null, pending: false, error: code }
    }
    const hold = sent.held
    if (!hold) return { ...out, message: sent.id }
    const record = (step: string, write: () => void) => {
      try {
        write()
      } catch (error) {
        this.deps.log?.("relay_obj_bookkeeping_failed", {
          account: this.account,
          step,
          hold: hold.hold_id,
          comment: spec.comment,
          error: error instanceof Error ? error.name : "error",
        })
      }
    }
    record("hold marker", () => core.objectives.askSent(spec.comment!, { error: "held" }))
    record("hold record", () => core.objState(`hold:${hold.hold_id}`, JSON.stringify(obj)))
    return { ...out, message: null, pending: false, held: true }
  }

  /** Remember only completed publications, so the host can retry a failed callback. */
  private objPublish(kind: "event" | "chat", stream: string, seq: unknown, publish: (emit: NonNullable<HubDeps["objDashboard"]>) => unknown): void {
    const emit = this.deps.objDashboard
    if (!emit) return
    const key = Number.isSafeInteger(seq) ? JSON.stringify([this.account, kind, stream, seq]) : null
    if (key && this.objPublished.has(key)) return
    if (publish(emit) === false || !key) return
    this.objPublished.add(key)
    if (this.objPublished.size > 4096) this.objPublished.delete(this.objPublished.values().next().value!)
  }

  /** routes objectives messages to machines that serve objectives, tells dashboards of events and chats, and starts chats on their machines */
  objFlush(): void {
    if (this.directoryUnavailable || this.directoryPending) return
    let retry = true
    try {
      retry = this.objDrain()
    } catch (error) {
      this.deps.log?.("relay_obj_flush_failed", { account: this.account, error: error instanceof Error ? error.name : "error" })
    }
    if (retry) this.objRetryAt ??= this.now() + FederatedCore.OBJ_RETRY_MS
    else this.objRetryAt = null
  }

  private collectObjOutbox(core: FederatedCore): void {
    const previous = this.beforeReviews
    if (!previous) return
    const prior = previous.core.takeObjOutbox()
    // biome-ignore-start lint/complexity/useLiteralKeys: only the live core may retry an entry, with its original budget
    const out = core["objOut"]
    const failures = previous.core["objFailures"]
    const liveFailures = core["objFailures"]
    // biome-ignore-end lint/complexity/useLiteralKeys: only the live core may retry an entry, with its original budget
    if (previous.pending) {
      const { deliveries, events, chats } = previous.pending
      for (const queue of [deliveries, events, chats]) {
        for (const entry of queue) {
          const failure = failures.get(entry)
          if (!failure) continue
          liveFailures.set(entry, failure)
          failures.delete(entry)
        }
      }
      prior.deliveries = deliveries.concat(prior.deliveries)
      prior.events = events.concat(prior.events)
      prior.chats = chats.concat(prior.chats)
      delete previous.pending
    }
    out.deliveries = mergeOutbox(prior.deliveries, out.deliveries, (d) => ["deliveries", d.seqs[0]])
    out.events = mergeOutbox(prior.events, out.events, (e) => [e.space, e.seq])
    out.chats = mergeOutbox(prior.chats, out.chats, (c) => ("message" in c ? [c.message.chat, c.message.message.seq] : undefined))
  }

  private objDrain(): boolean {
    const core = this.relay
    this.collectObjOutbox(core)
    return core.flushObjOutbox(
      {
        deliveries: (d) => {
          const endpoint = d.endpoints[0]!
          const machine = core.machineOf(endpoint)
          if (machine === null || this.objMachine(machine)) this.route(d.seqs[0]!, endpoint)
        },
        events: (e) => {
          const frame = (event: typeof e.event) => ({ type: "obj", at: new Date(this.now()).toISOString(), space: e.event.space, seq: e.seq, event })
          this.objPublish("event", e.space, e.seq, (emit) =>
            emit(
              frame(e.event),
              ({ member, role }) => !!core.objPrincipal(member) && core.objectives.sees(this.dashCaller(member, role), e.space),
              ({ member, role }) => frame(core.objectives.eventFor(this.dashCaller(member, role), e.event)),
            ),
          )
        },
        chats: (entry) => {
          if ("message" in entry)
            this.objPublish("chat", entry.message.chat, entry.message.message.seq, (emit) =>
              emit(
                { type: "obj_chat", chat: entry.message.chat, message: entry.message.message },
                ({ member, role }) => !!core.objPrincipal(member) && core.objectives.chatReader(this.dashCaller(member, role), entry.message.chat),
              ),
            )
          else if ("start" in entry) this.objChatStart(entry.start)
          else this.objChatEnd(entry.end)
        },
      },
      "independent",
      (queue, attempts, dropped, error, entry) => {
        const kind = "start" in entry ? "start" : "end" in entry ? "end" : "message" in entry ? "chat" : "event" in entry ? "event" : "delivery"
        this.deps.log?.("relay_obj_flush_failed", {
          account: this.account,
          queue,
          kind,
          attempts,
          dropped,
          error: error instanceof Error ? error.name : "error",
        })
      },
    )
  }

  /** Read the machine, pins and committed states together, including when none of the ids match. */
  private objChatSync(conn: HubConn, params: Params): { states: string[] } {
    const { chats } = params
    if (!Array.isArray(chats) || !chats.length || Object.keys(params).some((k) => k !== "chats"))
      throw new RelayError("invalid_params", "chats is a nonempty list of chat ids and endpoints")
    if (chats.length > 64) throw new RelayError("too_large", "at most 64 chats per call")
    const ids = new Set<string>()
    for (const value of chats) {
      const entry = object(value, "chat entry")
      const { chat, endpoint } = entry
      if (
        Object.keys(entry).some((k) => k !== "chat" && k !== "endpoint") ||
        typeof chat !== "string" ||
        !/^chat_[A-Za-z0-9_-]+$/.test(chat) ||
        typeof endpoint !== "string" ||
        !/^chat-[a-z0-9]{6}$/.test(endpoint) ||
        ids.has(chat)
      )
        throw new RelayError("invalid_params", "each entry names a distinct chat id and its chat endpoint handle")
      ids.add(chat)
    }
    const now = this.now()
    const { tokenId, actorId, userId } = conn.grant
    if (!this.deps.sockets().some((s) => s.conn.id === conn.id)) throw new RelayError("unauthorized", "the bridge is no longer current")
    let rows: { state: string }[]
    try {
      rows = this.deps.sql.all(
        `SELECT CASE
           WHEN c.state IN ('starting', 'ready') THEN c.state
           WHEN c.state IN ('ended', 'failed') AND c.ended_at > ? THEN 'stop'
           ELSE 'unknown' END AS state
         FROM machines m CROSS JOIN json_each(?) entry
         LEFT JOIN hub_chat_binding p ON p.chat = json_extract(entry.value, '$.chat') AND p.binding = m.grant_binding
         LEFT JOIN obj_chats c ON c.id = p.chat AND c.machine = m.name AND c.endpoint = json_extract(entry.value, '$.endpoint')
         WHERE m.name = ? AND m.kind = 'bridge' AND m.objectives = 1 AND m.grant_binding = ?
           AND m.token_id = ? AND m.actor_id IS ? AND m.user_id IS ?
         ORDER BY entry.key`,
        now - DAY_MS,
        JSON.stringify(chats),
        conn.machine,
        conn.grantBinding!,
        tokenId,
        actorId,
        userId,
      )
    } catch {
      throw new RelayError("unavailable", "could not read chat states")
    }
    if (!rows.length) throw new RelayError("unauthorized", "the machine binding is no longer current")
    return { states: rows.map((row) => row.state) }
  }

  /** Pin a negotiated start before sending. A null result skips a replay without failing the chat. */
  private objChatBridge(
    machine: string | null,
    chat: string,
    launch?: Parameters<import("@scp-dev/core").ObjHost["startChat"]>[0],
  ): HubSocket | null | undefined {
    if (!machine) return
    const bridge = this.deps.sockets().find((s) => s.conn.role === "bridge" && s.conn.machine === machine && !this.gone.has(s.conn.id))
    if (!bridge || bridge.conn.grant.expiresAt <= this.now()) return
    const { grant, grantBinding } = bridge.conn
    const chatSync = bridge.conn.chatSync === true
    let pinning = false
    try {
      return this.tx(() => {
        const row = one<{ grant_binding: string | null; binding: string | null }>(
          this.deps.sql,
          `SELECT m.grant_binding, p.binding FROM machines m LEFT JOIN hub_chat_binding p ON p.chat = ?
           WHERE m.name = ? AND m.kind = 'bridge' AND m.objectives = 1 AND m.token_id = ? AND m.actor_id IS ? AND m.user_id IS ?`,
          chat,
          machine,
          grant.tokenId,
          grant.actorId,
          grant.userId,
        )
        if (!row) return
        if (launch && (launch.source_rev || bridge.conn.chatSources)) {
          if (
            !launch.source_rev ||
            launch.source_link !== bridge.conn.id ||
            !bridge.conn.chatSources ||
            grantBinding !== row.grant_binding ||
            !this.relay.currentChatSource(launch.source, bridge.conn.id, launch.source_rev, launch.harness, launch.mode)
          )
            return
        }
        if (launch && chatSync && row.binding === null) {
          if (!grantBinding || grantBinding !== row.grant_binding) return
          pinning = true
          const pinned = one(
            this.deps.sql,
            `INSERT INTO hub_chat_binding (chat, binding)
             SELECT id, ? FROM obj_chats WHERE id = ? AND machine = ? AND source = ? AND endpoint = ? AND state = 'starting' RETURNING chat`,
            grantBinding,
            chat,
            machine,
            launch.source,
            launch.endpoint,
          )
          pinning = false
          if (pinned) return bridge
        }
        if (launch) {
          const current = one<{ starting: number }>(
            this.deps.sql,
            `SELECT state = 'starting' AS starting FROM obj_chats WHERE id = ? AND machine = ? AND source = ? AND endpoint = ?`,
            chat,
            machine,
            launch.source,
            launch.endpoint,
          )
          if (!current) return
          if (!current.starting) return null
          if (chatSync && row.binding === null) return
        }
        if (row.binding !== null && (row.binding !== grantBinding || row.binding !== row.grant_binding)) return
        return bridge
      })
    } catch (error) {
      this.deps.log?.("relay_chat_binding_failed", { account: this.account, machine, action: launch ? "start" : "end" })
      if (!pinning) throw error
      return undefined
    }
  }

  /** a side chat that ended stops its launcher, through the bridge of its machine */
  private objChatEnd(chat: { chat: string; endpoint: string; machine: string | null }): void {
    const bridge = this.objChatBridge(chat.machine, chat.chat)
    if (bridge) this.write(bridge, { jsonrpc: "2.0", method: "obj_chat_end", params: { chat: chat.chat, endpoint: chat.endpoint } })
  }

  private dashCaller(member: string, role: string | null): ObjCaller {
    const current = this.relay.memberRole(member)
    if (current !== undefined) role = current
    return { principal: member, kind: "member", steward: role === "owner" || role === "admin" }
  }

  /** whether a machine serves objectives: a client machine, or one whose bridge said `objectives` */
  private objMachine(machine: string): boolean {
    const row = one<{ kind: string; objectives: number | null }>(this.deps.sql, `SELECT kind, objectives FROM machines WHERE name = ?`, machine)
    return row !== undefined && (row.kind === "client" || row.objectives === 1)
  }

  /** a side chat of a mirrored endpoint starts on its machine, through a bridge that serves objectives; otherwise it fails */
  private objChatStart(chat: Parameters<import("@scp-dev/core").ObjHost["startChat"]>[0]): void {
    const core = this.relay
    const machine = core.machineOf(chat.source)
    const bridge = this.objChatBridge(machine, chat.chat, chat)
    if (bridge === null) return
    if (!bridge) {
      if (!one(this.deps.sql, `SELECT 1 FROM obj_chats WHERE id = ? AND state = 'starting'`, chat.chat)) return
      core.objectives.chatFailed(chat.chat, machine ? "could not dispatch the chat to the agent's machine" : "the agent runs on no bridged machine")
      return
    }
    const handle = core.whoami(chat.source).address
    this.write(bridge, {
      jsonrpc: "2.0",
      method: "obj_chat",
      params: {
        chat: chat.chat,
        chat_endpoint: chat.endpoint,
        ...(chat.source_rev ? { source_rev: chat.source_rev } : {}),
        endpoint: handle,
        mode: chat.mode,
        seed: chat.seed,
        item: chat.item,
        at_seq: chat.at_seq,
        token: chat.token,
      },
    })
  }

  /** a credential that ended (a revoked device or token, a signed-out session): an objectives call over HTTP it carries runs no further entry */
  endCredential(credential: string): void {
    const now = this.now()
    for (const [id, at] of this.endedCredentials) if (at <= now - ENDED_CREDENTIAL_MS) this.endedCredentials.delete(id)
    this.endedCredentials.set(credential, now)
    for (const c of this.objCredentials) if (c.credential === credential) c.ended = true
  }

  /**
   * `POST /obj/rpc` for a signed-in member: one JSON-RPC request or a batch of at most 20, answered in kind; `credential` is what
   * signed it in and `expires` when it ends
   */
  async objRpc(
    member: { member: string; name: string; role: HubRole | null; scoped: boolean; credential?: string; expires?: number },
    body: unknown,
  ): Promise<unknown> {
    const signedIn = {
      credential: member.credential ?? "",
      ended: member.credential !== undefined && this.endedCredentials.has(member.credential),
      expires: member.expires,
    }
    if (member.credential === undefined) return this.objRpcAs(member, body, signedIn)
    this.objCredentials.add(signedIn)
    try {
      return await this.objRpcAs(member, body, signedIn)
    } finally {
      this.objCredentials.delete(signedIn)
    }
  }

  private async objRpcAs(
    member: { member: string; name: string; role: HubRole | null; scoped: boolean },
    body: unknown,
    signedIn: { ended: boolean; expires: number | undefined },
  ): Promise<unknown> {
    let caller: ObjCaller | undefined
    const one1 = async (request: unknown) => {
      const r = (request ?? {}) as Request
      const valid = !!request && typeof request === "object" && !Array.isArray(request)
      const id = valid && (typeof r.id === "string" || typeof r.id === "number") ? r.id : null
      if (!valid || r.jsonrpc !== "2.0" || (r.id !== undefined && r.id !== null && id === null))
        return { jsonrpc: "2.0", id, error: { code: -32600, message: "invalid request", data: { code: "invalid_params" } } }
      try {
        if (
          typeof r.method !== "string" ||
          !r.method.startsWith("obj_") ||
          ["obj_forward", "obj_watch", "obj_chat_sync", "obj_chat_state", "obj_chat_reply", "obj_grant_map"].includes(r.method)
        )
          throw new RelayError("method_not_found", "an objectives method")
        const params = r.params === undefined ? {} : object(r.params, "params")
        await this.objListMembers()
        if (signedIn.ended || (signedIn.expires !== undefined && signedIn.expires <= this.now()))
          throw new RelayError("unauthorized", "the credential or session ended")
        caller ??= this.memberCaller(
          member.member.replace(/^mb_/, "") === "0" ? null : member.member.replace(/^mb_/, ""),
          member.role,
          member.scoped,
          member.name,
        )
        const now = this.stillCaller(caller)
        const result = await this.objCall(now, r.method, params, this.relay.humanId(), true)
        return { jsonrpc: "2.0", id, result }
      } catch (error) {
        return { jsonrpc: "2.0", id, error: rpcError(error) }
      }
    }
    if (Array.isArray(body)) {
      if (body.length > 20) return { jsonrpc: "2.0", id: null, error: rpcError(new RelayError("too_large", "a batch has at most 20 requests")) }
      const out: unknown[] = []
      for (const request of body) out.push(await one1(request))
      return out
    }
    return one1(body)
  }

  /** a member's unread objectives notifications, for the dashboard's `obj_inbox` frame */
  objUnread(member: string): number {
    return this.relay.objPrincipal(member) ? this.relay.objectives.unread(member) : 0
  }

  /** `GET /obj/bootstrap`: what the app paints first, for a member */
  async objBootstrap(member: { member: string; name: string; role: HubRole | null; scoped: boolean }): Promise<Record<string, unknown>> {
    await this.objListMembers()
    const core = this.relay
    const caller = this.memberCaller(
      member.member.replace(/^mb_/, "") === "0" ? null : member.member.replace(/^mb_/, ""),
      member.role,
      member.scoped,
      member.name,
    )
    this.stillCaller(caller)
    const spaces = core.objCallAs(caller, "obj_spaces", {}) as { spaces: unknown[]; principals: unknown }
    const views: unknown[] = []
    let cursor: string | null = null
    do {
      const page = core.objCallAs(caller, "obj_records", {
        type: "view",
        space: null,
        limit: core.objectives.limits.objPageMax,
        ...(cursor === null ? {} : { cursor }),
      }) as { records: unknown[]; cursor: string | null }
      views.push(...page.records)
      cursor = page.cursor ?? null
    } while (cursor)
    const inbox = core.objCallAs(caller, "obj_inbox", { limit: 1 }) as { unread: number }
    return {
      me: core.objPrincipal(caller.principal),
      member: { id: member.member, name: core.objPrincipal(caller.principal)?.name ?? member.name, role: core.memberRole(caller.principal) ?? member.role },
      spaces: spaces.spaces,
      views,
      unread: inbox.unread,
      limits: core.objectives.limits,
      capabilities: ["objectives", ...core.objParts()],
      principals: spaces.principals,
    }
  }

  /** whether a machine's endpoints take part in topics: a client machine, or one whose bridge said `topics` */
  private topicMachine(machine: string): boolean {
    const row = one<{ kind: string; topics: number | null }>(this.deps.sql, `SELECT kind, topics FROM machines WHERE name = ?`, machine)
    return row !== undefined && (row.kind === "client" || row.topics === 1)
  }

  private async bridgeGrantMap(socket: HubSocket, p: Params): Promise<unknown> {
    const conn = socket.conn
    const machine = conn.machine!
    const { binding, op_id, from, from_holder, child, child_holder, title, granter_item } = p
    const fields = ["binding", "op_id", "from", "from_holder", "child", "child_holder", "objective", "title", "granter_item"]
    const holder = (h: unknown): h is string => typeof h === "string" && /^[A-Za-z0-9_:-]{1,127}$/.test(h)
    if (
      Object.keys(p).some((key) => !fields.includes(key)) ||
      typeof binding !== "string" ||
      typeof op_id !== "string" ||
      typeof from !== "string" ||
      (from === "" ? from_holder !== undefined : !validHandle(from) || !holder(from_holder)) ||
      typeof child !== "string" ||
      !validHandle(child) ||
      !holder(child_holder) ||
      typeof title !== "string" ||
      !title.trim() ||
      title.length > 256
    )
      throw new RelayError("invalid_params", "invalid bridge grant parameters")
    const core = this.relay
    const objective = core.grantObjective(p.objective)
    if (objective.item ? granter_item !== undefined : typeof granter_item !== "string" || !/^obj_[^/\s]+$/.test(granter_item))
      throw new RelayError("invalid_params", "granter_item is required only for an implicit parent")
    await this.objListMembers()
    this.checkBinding(socket)
    this.refuseDenied(socket)
    const { tokenId, actorId } = conn.grant
    if (
      this.gone.has(conn.id) ||
      conn.grantBinding !== binding ||
      !this.deps.sockets().some((s) => s.conn.id === conn.id) ||
      !one(
        this.deps.sql,
        `SELECT 1 FROM machines WHERE name = ? AND token_id = ? AND actor_id IS ? AND grant_binding = ? AND kind = 'bridge' AND objectives = 1`,
        machine,
        tokenId,
        actorId,
        binding,
      )
    )
      throw new RelayError("unauthorized", "the grant binding is no longer current")
    const role = core.memberRole(`mb_${actorId ?? "0"}`)
    const ended = role === MEMBER_ENDED || (this.deps.objDirectory && role === undefined)
    if (ended || (!from && !fullLogin(conn.grant))) throw new RelayError("unauthorized", "the bridge cannot attest this granter")
    const issuer = core.grantMirror(machine, from, typeof from_holder === "string" ? from_holder : undefined)
    const worker = core.grantMirror(machine, child, child_holder)
    const caller = this.bridgeObjCaller(conn, machine, issuer, false)
    return core.objectives.mapGrantReceipt(`bridge:${this.account}:${binding}`, op_id, caller, {
      from: issuer,
      ...(typeof from_holder === "string" ? { from_holder } : {}),
      child: worker,
      child_holder,
      objective,
      title,
      ...(typeof granter_item === "string" ? { granter_item } : {}),
    })
  }

  /** who a bridge's forwarded objectives call acts as: its machine's human as the member who bound the machine, an agent as itself */
  private bridgeObjCaller(conn: HubConn, machine: string, sender: string, narrow: boolean): ObjCaller {
    if (this.relay.whoami(sender).kind !== "human") return { principal: sender, kind: "agent", steward: false, ...(narrow ? { readOnly: true } : {}) }
    const bound = this.boundBy(machine)
    if (!bound || bound.actor_id !== conn.grant.actorId) throw new RelayError("unauthorized", "machine binding changed")
    return this.memberCaller(conn.grant.actorId, conn.grant.role, !fullLogin(conn.grant) || narrow)
  }

  /** a topic method as `me` on `machine`: a client's own call, or one a bridge forwarded for its endpoint */
  private async topicCall(
    machine: string | null,
    me: string,
    method: string,
    params: Params,
    origin: { tty?: boolean },
    narrow = false,
    objCaller?: () => ObjCaller,
    validate?: () => void,
  ): Promise<unknown> {
    const core = this.relay
    const name = typeof params.topic === "string" ? params.topic.slice(params.topic.lastIndexOf("#") + 1) : ""
    if (this.deps.objectives !== false && objCaller && name.startsWith("obj.")) {
      if (method !== "subscribe" && method !== "unsubscribe" && method !== "mute")
        throw new RelayError("invalid_params", "an objectives topic takes subscribe, unsubscribe and mute only")
      const on = method === "subscribe" || (method === "mute" && params.muted === false)
      const replay = method === "subscribe" && params.replay !== undefined ? { replay: params.replay } : {}
      return this.objCall(objCaller(), "obj_subscribe", { topic: params.topic, on, ...replay }, me, false, this.limits.httpWaitS, validate)
    }
    const row = core.whoami(me)
    const actor: ScopeActor =
      row.kind === "human" ? { kind: "human", tty: origin.tty === true && !narrow } : { kind: "endpoint", id: me, auth: narrow ? "lineage" : "session" }
    if (!core.topicMember(me)) throw new RelayError("invalid_params", `${row.address} is on a machine whose broker does not serve topics`)
    const org = typeof params.topic === "string" && isTopicAddress(params.topic) ? parseTopic(params.topic, []).org : null
    if (org !== null && org !== this.account) return this.xtopicCall(me, org, method, params)
    switch (method) {
      case "topic_create":
        return core.within(machine, () => core.topicCreate(actor, params, me))
      case "topic_add":
        return core.within(machine, () => core.topicAdd(actor, params, me))
      case "topic_open":
        return core.within(machine, () => core.topicOpen(actor, params, me))
      case "topic_rm":
        return core.within(machine, () => core.topicRm(actor, params, me))
      case "topics":
        return core.within(machine, () => core.topics(me, { topic: params.topic }))
      case "subscribe": {
        const gate = this.judgeGate()
        const done = core.within(machine, () =>
          core.subscribe(me, { topic: params.topic, replay: params.replay }, gate ? (from, to) => gate.crosses(from, to) : undefined),
        )
        for (const seq of done.seqs) this.route(seq, me)
        return { topic: done.topic, cursor: done.cursor, replayed: done.replayed }
      }
      case "unsubscribe":
        return core.within(machine, () => core.unsubscribe(me, { topic: params.topic }))
      case "mute":
        return core.within(machine, () => core.mute(me, { topic: params.topic, muted: params.muted }))
      case "publish": {
        serverFields(params)
        if ("to" in params) throw new RelayError("invalid_params", "a publish names its topic, not to")
        if (!isTopicAddress(params.topic)) throw new RelayError("invalid_params", "topic is <org>/#<name>")
        if (params.attachments !== undefined) throw new RelayError("invalid_params", "a global topic takes no attachments")
        const { topic, ...rest } = params
        const send = { ...(rest as unknown as Omit<SendParams, "to">), to: String(topic) } as SendParams
        const at = { ...origin, ...(row.kind === "human" && origin.tty !== true ? { unverified: true } : {}) }
        const gate = this.judgeGate(send.client_id)
        if (!gate) return publishWire(await this.publishContacts(me, this.publishOn(machine, me, send, at), send), String(topic))
        const audience = core.within(machine, () => core.topicAudience(me, topic, at.unverified === true))
        const judged: Deliver = async (from, sent, at) =>
          (await this.publishContacts(
            from,
            this.publishOn(at.machine ?? null, from, sent, at, (to) => audience.has(to) || !gate.crosses(from, to)),
            sent,
          )) as unknown as SendResult
        return publishWire(await gate.send(me, send, { ...at, machine }, judged), String(topic))
      }
    }
    throw new RelayError("method_not_found", `no method ${method}`)
  }

  // push and wait

  private delivered(from: string, result: SendResult | Published, kind: string): void {
    const core = this.relay
    core.observe(from)
    for (const delivery of result.deliveries) core.observe(delivery.endpoint)
    this.surface()
    for (const delivery of result.deliveries) this.route(delivery.seq, delivery.endpoint)
    this.fleet({
      type: "message",
      machine: core.machineOf(from),
      id: result.id,
      thread: result.thread,
      kind,
      from: core.addressOf(from),
      to: result.deliveries.map((d) => d.address),
      hop: result.hop,
    })
  }

  /**
   * a bridge's metadata for deliveries its broker made on its own machine: counted for the graph and streamed to watchers and the
   * dashboard as `local`; unknown endpoints and malformed events are skipped
   */
  private localEvents(machine: string, value: unknown): number {
    if (!Array.isArray(value) || value.length > LOCAL_EVENTS.perFrame)
      throw new RelayError("invalid_params", `events is a list of at most ${LOCAL_EVENTS.perFrame}`)
    const core = this.relay
    const now = this.now()
    const resolve = (handle: unknown): string | null => {
      try {
        return core.remoteEndpoint(machine, handle)
      } catch {
        return null
      }
    }
    let recorded = 0
    const counted: number[] = []
    for (const raw of value) {
      if (typeof raw !== "object" || raw === null) continue
      const event = raw as Params
      const kind = (LOCAL_EVENT_KINDS as readonly unknown[]).includes(event.kind) ? (event.kind as string) : null
      const at = typeof event.at === "number" && Number.isFinite(event.at) ? Math.min(Math.max(event.at, now - LOCAL_EVENTS.maxAgeMs), now) : null
      const from = resolve(event.from)
      if (!kind || at === null || !from || !Array.isArray(event.to) || event.to.length > LOCAL_EVENTS.recipients) continue
      const to = [...new Set(event.to.map(resolve).filter((id): id is string => id !== null && id !== from))]
      if (!to.length) continue
      for (const ep of to) this.deps.sql.all(`INSERT INTO local_events (from_ep, to_ep, at) VALUES (?, ?, ?)`, from, ep, at)
      for (const ep of [from, ...to]) core.observe(ep, at)
      this.fleet({
        type: "message",
        machine,
        local: true,
        ...(typeof event.id === "string" && HASH_ID.test(event.id) ? { id: event.id } : {}),
        ...(typeof event.thread === "string" && HASH_ID.test(event.thread) ? { thread: event.thread } : {}),
        kind,
        from: core.addressOf(from),
        to: to.map((ep) => core.addressOf(ep)),
      })
      if (kind === "message" || kind === "request" || kind === "reply") counted.push(at)
      recorded++
    }
    countLocal(this.deps.sql, counted)
    return recorded
  }

  private storeMessage<T extends SendResult | Published>(sender: string, send: SendParams, method: string, hold: string | undefined, commit: () => T): T {
    const bytes = typeof send.body === "string" ? new TextEncoder().encode(send.body).length : 0
    const cap = this.limits.storedBytes
    if (send.client_id && (this.stored === null || this.stored + bytes > cap)) {
      const key = cleanText(send.client_id, "client_id", 128)
      const now = this.now()
      // Core checks the payload and resolves duplicate releases. Use one instant so the key cannot expire between checks.
      if (
        key &&
        one(this.deps.sql, "SELECT 1 FROM idempotency WHERE from_ep = ? AND client_id = ? AND created_at >= ?", sender, key, now - LIMITS.idempotencyS * 1000)
      ) {
        this.retryAt = now
        try {
          return commit()
        } finally {
          this.retryAt = null
        }
      }
    }
    if (this.storedNow() + bytes > cap) {
      this.relay.record("refuse", sender, null, { code: "too_large" })
      throw new RelayError(
        "too_large",
        `the account relay holds its cap of ${cap} bytes of message bodies; ack or let messages expire, or release a machine with ${CLI_NAME} machines rm`,
      )
    }
    const result = commit()
    if (!result.duplicate) {
      this.afterCommit(method, () => this.stash(bytes), hold)
      this.afterCommit(method, () => this.delivered(sender, result, send.kind ?? "message"), hold)
    }
    return result
  }

  private afterCommit<T>(method: string, notify: () => Promise<T>, hold?: string): Promise<T | undefined> | undefined
  private afterCommit<T>(method: string, notify: () => T, hold?: string): T | undefined
  private afterCommit<T>(method: string, notify: () => T | Promise<T>, hold?: string): T | Promise<T | undefined> | undefined {
    try {
      const result = notify()
      return result instanceof Promise ? result.catch((error) => this.logAfterCommit(method, error, hold)) : result
    } catch (error) {
      return this.logAfterCommit(method, error, hold)
    }
  }

  private logAfterCommit(method: string, error: unknown, hold?: string): undefined {
    try {
      this.deps.log?.("relay_after_commit_error", {
        account: this.account,
        method,
        ...(hold ? { hold } : {}),
        error: error instanceof Error ? error.name : "error",
      })
    } catch {}
  }

  /** bytes of message bodies held, and of the messages from other accounts */
  private storedNow(): number {
    const xinbox = this.deps.crossAccount ? ` + (SELECT COALESCE(SUM(LENGTH(CAST(message AS BLOB))), 0) FROM xinbox)` : ""
    this.stored ??= one<{ n: number }>(this.deps.sql, `SELECT (SELECT COALESCE(SUM(LENGTH(CAST(body AS BLOB))), 0) FROM messages)${xinbox} AS n`)!.n
    return this.stored
  }

  private stash(bytes: number): void {
    if (this.stored !== null) this.stored += bytes
  }

  /**
   * wakes direct waiters and pushes a delivery for a mirrored row to the subscribed bridge of its machine; with none subscribed, a hibernated
   * row's machine waker is called
   */
  private route(seq: number, endpoint: string): void {
    const delivery = this.relay.delivery(seq)
    if (!delivery || delivery.recipient !== endpoint || !this.relay.canReceiveObjective(endpoint, delivery.message)) return
    this.wake(endpoint)
    if (!delivery.endpoint || !delivery.mirrored) return
    const machine = delivery.endpoint.slice(0, delivery.endpoint.indexOf("/"))
    if ((delivery.message as { obj?: unknown }).obj != null && !this.objMachine(machine)) return
    let pushed = false
    for (const socket of this.deps.sockets()) {
      if (socket.conn.role === "bridge" && socket.conn.subscribed && socket.conn.machine === machine) {
        if (this.relay.isObjectiveMessage(delivery.message)) {
          try {
            this.checkBinding(socket)
          } catch (error) {
            if (error instanceof RelayError && (error.code === "unauthorized" || error.code === "unavailable")) continue
            throw error
          }
        }
        this.write(socket, { jsonrpc: "2.0", method: "deliver", params: { seq, endpoint: delivery.endpoint, message: delivery.message } })
        pushed = true
      }
    }
    if (!pushed && delivery.recipient) this.machineWake(machine, delivery.recipient, delivery.message)
  }

  /** sets or (with a null url) clears the bridge's own machine waker: an https URL (http only to this host) and the secret that signs its calls */
  private setMachineWake(machine: string, url: unknown, secret: unknown): { set: boolean } {
    if (url === null || url === undefined) {
      this.deps.sql.all(`UPDATE machines SET wake_url = NULL, wake_secret = NULL WHERE name = ?`, machine)
      this.forgetWakeHold(machine)
      this.relay.record("machine_wake_set", null, machine, { machine, set: false })
      return { set: false }
    }
    if (typeof url !== "string" || url.length > MACHINE_WAKE_URL_CHARS || !wakeUrl(url))
      throw new RelayError("invalid_params", `url is an https URL of at most ${MACHINE_WAKE_URL_CHARS} characters (http only to localhost)`)
    if (typeof secret !== "string" || secret.length < 16 || secret.length > 256)
      throw new RelayError("invalid_params", "secret is 16 to 256 characters, and a url needs one")
    this.deps.sql.all(`UPDATE machines SET wake_url = ?, wake_secret = ? WHERE name = ?`, url, secret, machine)
    this.forgetWakeHold(machine)
    this.relay.record("machine_wake_set", null, machine, { machine, set: true })
    return { set: true }
  }

  /**
   * forgets the machine waker holds of `machine`, or of every machine: a decline, the debounce and the failure backoff, so the next
   * message to a hibernated row calls its waker at once (for example once an embedder's budget allows wakes again), and a message
   * already queued for one calls it now; how many it forgot
   */
  clearWakeHold(machine?: string): number {
    const machines = this.forgetWakeHold(machine)
    void this.wakeQueued(machines, new Set(machines))
    return machines.length
  }

  /** the least time from a declined call to the wake for queued mail its hold's end makes, so a short hold cannot loop at the alarm */
  private declineRetryMs(): number {
    return Math.max(this.wakeOptions.debounceS * 1000, MIN_ALARM_MS)
  }

  /** clears the machine waker holds of `machine`, or of every machine; the machines it cleared */
  private forgetWakeHold(machine?: string): string[] {
    const rows =
      machine === undefined
        ? this.deps.sql.all<{ machine: string }>(`DELETE FROM machine_wakes RETURNING machine`)
        : this.deps.sql.all<{ machine: string }>(`DELETE FROM machine_wakes WHERE machine = ? RETURNING machine`, machine)
    for (const view of this.relay.endWaking(Number.POSITIVE_INFINITY, machine)) this.wokeNot(view)
    return rows.map((row) => row.machine)
  }

  /**
   * after holds on `machines` ended: for each, one waker call for its oldest queued message a delivery would have called for, under the
   * same debounce, waking and per-hour caps; another account's only with cross-account wakes on, against the contacts as they are now.
   * A `retrying` machine whose scan a racing call or a failed contacts load cut short keeps a retry a debounce (at least a minute) later
   */
  private async wakeQueued(machines: string[], retrying: ReadonlySet<string> = new Set(), listed?: boolean): Promise<void> {
    if (!machines.length || (!this.deps.machineWake && !this.deps.fetch)) return
    const before = new Map(machines.map((machine) => [machine, this.wakeCall(machine)]))
    let loaded = true
    if (this.wakeOptions.crossAccount && this.deps.crossAccount) {
      this.wakeCalls++
      try {
        const senders = await this.xinbound().catch(() => null)
        loaded = senders !== null
        this.relay.xsenders(senders)
      } finally {
        this.wakeCalls = Math.max(0, this.wakeCalls - 1)
      }
    }
    if (this.deps.objDirectory && this.deps.objectives !== false && this.holdsObjectives()) {
      const current = listed ?? (await this.tryObjDirectory())
      if (!current || this.directoryUnavailable || this.directoryPending) {
        for (const machine of machines) this.retryWake(machine, this.now() + this.declineRetryMs())
        return
      }
    }
    for (const [machine, call] of before) {
      try {
        const again = retrying.has(machine) ? this.now() + this.declineRetryMs() : Number.POSITIVE_INFINITY
        this.wakeQueuedOn(machine, call, again, loaded ? Number.POSITIVE_INFINITY : again)
      } catch (error) {
        if (retrying.has(machine)) this.retryWake(machine, this.now() + this.declineRetryMs())
        this.deps.log?.("relay_action", {
          account: this.account,
          machine,
          method: "machine_wake",
          code: "failed",
          error: error instanceof Error ? error.name : "error",
        })
      }
    }
  }

  private wakeCall(machine: string): string | null {
    return one<{ call: string | null }>(this.deps.sql, `SELECT call FROM machine_wakes WHERE machine = ?`, machine)?.call ?? null
  }

  /**
   * the queued-mail wake of `machine`; nothing once a call other than `before` started, as a message arriving meanwhile makes, though a
   * retry at `aborted` stays. When only per-hour caps refused another account's message, the alarm retries once the earliest such
   * refusal's windows reset, or at `retry` if that is sooner; a call for another message keeps that retry unless it is accepted
   */
  private wakeQueuedOn(machine: string, before: string | null, aborted: number, retry: number): void {
    if (this.wakeCall(machine) !== before) {
      this.retryWake(machine, aborted)
      return
    }
    const now = this.now()
    const state = this.wakeState(machine, now)
    if (state && state.next > now) {
      this.retryWake(machine, aborted)
      return
    }
    if (this.deps.sockets().some((s) => s.conn.role === "bridge" && s.conn.subscribed && s.conn.machine === machine && !this.gone.has(s.conn.id))) return
    if (!this.deps.machineWake && !one(this.deps.sql, `SELECT 1 FROM machines WHERE name = ? AND wake_url IS NOT NULL AND wake_secret IS NOT NULL`, machine))
      return
    const tried = new Set<string>()
    const capped = new Set<string>()
    for (let page = this.relay.pending(machine, 0); page.length; page = this.relay.pending(machine, page.at(-1)!.seq)) {
      for (const delivery of page) {
        if (!this.relay.canReceiveObjective(delivery.recipient, delivery.message)) continue
        const key = `${delivery.recipient} ${delivery.message.from.address}`
        if (tried.has(key)) continue
        const fromAccountId = this.relay.xaccountOf(delivery.seq) ?? undefined
        if (fromAccountId !== undefined) {
          if (!this.wakeOptions.crossAccount || !this.wakeTarget(machine, delivery.recipient, delivery.message, now)) {
            tried.add(key)
            continue
          }
          const reset = this.wakeAdmitted(fromAccountId, delivery.recipient, now, delivery.seq)
          if (reset !== null) {
            retry = Math.min(retry, reset)
            if (!capped.has(key)) this.deps.log?.("relay_action", { account: this.account, machine, method: "machine_wake", code: "rate_limited" })
            capped.add(key)
            continue
          }
        }
        tried.add(key)
        this.retryWake(machine, retry)
        this.machineWake(machine, delivery.recipient, delivery.message)
        if (this.wakeCall(machine) !== before) return
      }
    }
    this.retryWake(machine, retry)
  }

  /** has the alarm scan `machine`'s queued mail again at `at`, unless that is Infinity */
  private retryWake(machine: string, at: number): void {
    if (!Number.isFinite(at)) return
    this.deps.sql.all(
      `INSERT INTO machine_wakes (machine, next, fails, retry_at) VALUES (?, 0, 0, ?) ON CONFLICT (machine) DO UPDATE SET retry_at = excluded.retry_at`,
      machine,
      at,
    )
  }

  /** a row that no longer shows waking, to watchers and the dashboard */
  private wokeNot(view: { machine: string; address: string; presence: Presence }): void {
    this.fleet({ type: "presence", machine: view.machine, endpoint: view.address, presence: view.presence, waking: false })
  }

  private wakeState(machine: string, now: number): WakeState | null {
    const row = one<{
      next: number
      fails: number
      declined: string | null
      declined_message: string | null
      declined_from: string | null
      declined_until: number | null
    }>(this.deps.sql, `SELECT next, fails, declined, declined_message, declined_from, declined_until FROM machine_wakes WHERE machine = ?`, machine)
    if (!row) return null
    const held =
      row.declined !== null && row.declined_message !== null && row.declined_from !== null && (row.declined_until === null || row.declined_until > now)
    return {
      next: row.next,
      fails: row.fails,
      declined: held ? { reason: row.declined!, message: row.declined_message!, from: row.declined_from!, until: row.declined_until } : null,
    }
  }

  private setWakeState(machine: string, state: WakeState): void {
    const d = state.declined
    this.deps.sql.all(
      `INSERT INTO machine_wakes (machine, next, fails, call, declined, declined_message, declined_from, declined_until) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
       ON CONFLICT (machine) DO UPDATE SET next = excluded.next, fails = excluded.fails, call = excluded.call, declined = excluded.declined,
       declined_message = excluded.declined_message, declined_from = excluded.declined_from, declined_until = excluded.declined_until`,
      machine,
      state.next,
      state.fails,
      state.call ?? null,
      d?.reason ?? null,
      d?.message ?? null,
      d?.from ?? null,
      d?.until ?? null,
    )
  }

  /**
   * counts one machine waker call a message of the account `fromAccountId` causes for `recipient`; null, or counting nothing past a cap,
   * when the refusing windows reset (Infinity under a cap of 0). With the queued message's `seq`, a message the sender's live window
   * already counted is charged to the target cap only
   */
  private wakeAdmitted(fromAccountId: string, recipient: string, now: number, seq?: number): number | null {
    const sender = `account:${fromAccountId}`
    const caps: [string, number][] = [
      [sender, this.wakeOptions.senderAccountPerHour],
      [`endpoint:${recipient}`, this.wakeOptions.targetPerHour],
    ]
    const counts = caps
      .filter(([, cap]) => cap !== Number.POSITIVE_INFINITY)
      .map(([key, cap]) => {
        const row = one<{ n: number; since: number }>(this.deps.sql, `SELECT n, since FROM wake_limits WHERE key = ?`, key)
        return row && now - row.since < WAKE_HOUR_MS ? { key, cap, n: row.n, since: row.since } : { key, cap, n: 0, since: now }
      })
    const window = counts.find((c) => c.key === sender)
    const counted =
      seq !== undefined &&
      window !== undefined &&
      window.n > 0 &&
      one(this.deps.sql, `SELECT 1 FROM wake_limits WHERE key = ? AND since = ?`, `seq:${seq}`, window.since) !== undefined
    const charged = counted ? counts.filter((c) => c !== window) : counts
    const full = charged.filter((c) => c.n >= c.cap)
    if (full.length) return Math.max(...full.map((c) => (c.cap > 0 && c.n > 0 ? c.since + WAKE_HOUR_MS : Number.POSITIVE_INFINITY)))
    for (const c of charged) this.deps.sql.all(`INSERT OR REPLACE INTO wake_limits (key, n, since) VALUES (?, ?, ?)`, c.key, c.n + 1, c.since)
    if (seq !== undefined && !counted) this.wakeCounted(fromAccountId, seq, now)
    return null
  }

  /** marks the queued message `seq` counted in its sender account's live window, so the window charges its later wakes to the target only */
  private wakeCounted(fromAccountId: string, seq: number, now: number): void {
    const row = one<{ since: number }>(this.deps.sql, `SELECT since FROM wake_limits WHERE key = ?`, `account:${fromAccountId}`)
    if (this.wakeOptions.senderAccountPerHour === Number.POSITIVE_INFINITY || !row || now - row.since >= WAKE_HOUR_MS) return
    this.deps.sql.all(`INSERT OR REPLACE INTO wake_limits (key, n, since) VALUES (?, 1, ?)`, `seq:${seq}`, row.since)
  }

  /** `recipient`'s view while it is a hibernated row of `machine`, not waking, that no decline of this message or its sender holds */
  private wakeTarget(machine: string, recipient: string, message: Envelope, now: number): EndpointView | null {
    const declined = this.wakeState(machine, now)?.declined
    if (declined && (declined.message === message.id || declined.from === message.from.address)) return null
    try {
      const view = this.relay.whoami(recipient)
      return view.presence === "hibernated" && !view.waking ? view : null
    } catch {
      return null
    }
  }

  /**
   * calls `machine`'s waker for its hibernated `recipient`: the embedder's `machineWake`, else the registered URL, signed. At most once per
   * debounce window (doubling after failures); an accepted call shows the row waking and holds further calls until it times out; a decline
   * counts toward nothing and holds calls for that message and its sender. With `fromAccountId`, a message from that other account, within
   * its per-hour caps, past which the alarm retries the queue once they reset; a queued message's caller admits it itself. The state lives in storage, so an evicted or restarted hub keeps it.
   * Metadata only
   */
  private machineWake(machine: string, recipient: string, message: Envelope, fromAccountId?: string): void {
    const embedded = this.deps.machineWake
    if (!embedded && !this.deps.fetch) return
    const options = this.wakeOptions
    const now = this.now()
    const state = this.wakeState(machine, now)
    if (state && state.next > now) return
    const view = this.wakeTarget(machine, recipient, message, now)
    if (!view) return
    const waker = embedded
      ? null
      : one<{ wake_url: string | null; wake_secret: string | null }>(this.deps.sql, `SELECT wake_url, wake_secret FROM machines WHERE name = ?`, machine)
    if (!embedded && (!waker?.wake_url || !waker.wake_secret)) return
    const reset = fromAccountId === undefined ? null : this.wakeAdmitted(fromAccountId, recipient, now)
    if (reset !== null) {
      this.deps.log?.("relay_action", { account: this.account, machine, method: "machine_wake", code: "rate_limited" })
      const pending = one<{ retry_at: number | null }>(this.deps.sql, `SELECT retry_at FROM machine_wakes WHERE machine = ?`, machine)?.retry_at ?? null
      this.retryWake(machine, pending === null ? reset : Math.min(pending, reset))
      return
    }
    const fails = state?.fails ?? 0
    const scheduled = now + options.debounceS * 1000
    const call = randomHex(8)
    const held = state?.declined ?? null
    this.setWakeState(machine, { next: scheduled, fails, call, declined: held })
    const fromAccount = message.from.account ?? this.account
    const event: MachineWakeEvent = {
      scp: 1,
      event: "machine_wake",
      account: this.account,
      machine,
      endpoints: [view.address],
      message: { id: message.id, from: message.from.address, kind: message.kind, thread: message.thread, created_at: message.created_at },
      from_account: fromAccount,
      same_account: fromAccount === this.account,
    }
    /** the call's outcome, unless a cleared hold, a new hibernation or a new registration replaced its state while it ran */
    const settle = (ok: boolean, declined: WakeDecline | undefined) => {
      const at = this.now()
      if (this.wakeCall(machine) !== call) return
      const kept = held && (held.until === null || held.until > at) ? held : null
      if (declined) {
        const until = Number.isFinite(options.declineHoldS) ? at + options.declineHoldS * 1000 : null
        this.setWakeState(machine, { next: now, fails, declined: { reason: declined, message: message.id, from: message.from.address, until } })
      } else if (ok) {
        const until = at + options.wakingTimeoutS * 1000
        const marked = this.relay.markWaking(recipient, until)
        this.setWakeState(machine, { next: marked ? Math.max(scheduled, until) : scheduled, fails: 0, declined: kept })
        this.deps.sql.all(`UPDATE machine_wakes SET retry_at = NULL WHERE machine = ?`, machine)
        if (marked) this.fleet({ type: "presence", machine, endpoint: view.address, presence: "hibernated", waking: true })
      } else {
        const next = fails + 1
        const backoff = Math.min(options.debounceS * 2 ** next, Math.max(options.backoffMaxS, options.debounceS))
        this.setWakeState(machine, { next: now + backoff * 1000, fails: next, declined: kept })
      }
    }
    this.wakeCalls++
    const done = (ok: boolean, detail: { status?: number; error?: string; declined?: WakeDecline }) => {
      this.wakeCalls = Math.max(0, this.wakeCalls - 1)
      try {
        settle(ok, detail.declined)
      } catch {}
      try {
        this.relay.record("machine_wake", null, machine, { machine, ok, ...detail })
      } catch {}
      this.deps.log?.("relay_action", {
        account: this.account,
        machine,
        method: "machine_wake",
        code: ok ? "ok" : detail.declined ? "declined" : "failed",
        ...detail,
      })
    }
    void (async () => {
      if (embedded) {
        const result = await embedded(event)
        const declined = result.ok ? undefined : (wakeDeclineOf(result.declined) ?? undefined)
        return done(result.ok, { ...(result.status !== undefined ? { status: result.status } : {}), ...(declined ? { declined } : {}) })
      }
      const body = JSON.stringify(event)
      const timestamp = String(now)
      const signature = await hmacHex(waker!.wake_secret!, `${timestamp}.${body}`)
      const response = await this.deps.fetch!(waker!.wake_url!, {
        method: "POST",
        headers: { "content-type": "application/json", "x-scp-timestamp": timestamp, "x-scp-signature": `sha256=${signature}` },
        body,
        signal: AbortSignal.timeout(MACHINE_WAKE_TIMEOUT_MS),
      })
      const declined = response.status === 403 ? await declineOf(response) : null
      done(response.status >= 200 && response.status < 300, { status: response.status, ...(declined ? { declined } : {}) })
    })().catch((error: unknown) => done(false, { error: error instanceof Error ? error.name : "error" }))
  }

  /** a machine's endpoint changes: `endpoints` to the other bridges, presence and status to watchers */
  private announce(machine: string, changes: MirrorChange[], full: boolean): void {
    if (changes.some((c) => c.presence && c.view.presence === "hibernated")) this.forgetWakeHold(machine)
    if (full || changes.length) {
      const moved = changes.map((c) => (c.was === undefined ? c.view : { ...c.view, was: c.was }))
      const endpoints = full ? this.fullRows(machine, moved) : moved
      this.toBridges(machine, { machine, endpoints, full })
    }
    for (const change of changes) {
      const view = change.view
      if (change.added || change.presence)
        this.fleet({ type: "presence", machine, endpoint: view.address, presence: view.presence, harness: view.harness, labels: view.labels })
      if (change.status && !change.added) this.fleet({ type: "status", machine, endpoint: view.address, status: view.status })
    }
    if (full || changes.some((c) => c.added || c.was !== undefined)) this.dash({ type: "endpoints", at: new Date(this.now()).toISOString(), machine })
  }

  /** the other bridges learn the mirrored agents activity made reachable, which hello and full announcements did not show them */
  private surface(): void {
    for (const [machine, endpoints] of this.relay.surfaced())
      for (let i = 0; i < endpoints.length; i += SURFACE_FRAME_ROWS)
        this.toBridges(machine, { machine, endpoints: endpoints.slice(i, i + SURFACE_FRAME_ROWS), full: false })
  }

  /** what a full announcement of `machine` carries: its rows a peer can reach and every row this mirror changed, so a peer learns one went offline, with their parents */
  private fullRows(machine: string, moved: RemoteView[]): RemoteView[] {
    return this.relay.remoteViews({ machine, reachable: true, keep: new Set(moved.map((view) => view.id)) })
  }

  /** a direct client's endpoint changed: the other bridges mirror it */
  private announceEndpoint(endpoint: string): void {
    const machine = this.relay.machineOf(endpoint)
    if (!machine) return
    const view = this.relay.remoteRowOf(machine, endpoint)
    if (view) this.toBridges(machine, { machine, endpoints: [view], full: false })
  }

  /** `own` tells each bridge whether a bound machine is its member's own device */
  private toBridges(machine: string, params: { machine: string; endpoints: RemoteView[]; full: boolean; released?: boolean }): void {
    const bound = this.boundBy(machine)
    const frames = new Map<boolean | undefined, string[]>()
    for (const socket of this.deps.sockets()) {
      if (socket.conn.role !== "bridge" || socket.conn.machine === machine) continue
      const own = bound ? (bound.actor_id ?? null) === (socket.conn.grant.actorId ?? null) : undefined
      let list = frames.get(own)
      if (list === undefined) {
        list = this.endpointFrames(params, own)
        frames.set(own, list)
      }
      const held = this.followUps.get(socket)
      if (held) held.push(...list)
      else for (const frame of list) this.writeText(socket, frame)
    }
  }

  private boundBy(machine: string): { actor_id: string | null } | undefined {
    return one<{ actor_id: string | null }>(this.deps.sql, `SELECT actor_id FROM machines WHERE name = ?`, machine)
  }

  /** whether `machine` is bound by the member of `socket`'s grant, unknown for a machine no one bound */
  private ownBy(machine: string, socket: HubSocket): boolean | undefined {
    const bound = this.boundBy(machine)
    return bound ? (bound.actor_id ?? null) === (socket.conn.grant.actorId ?? null) : undefined
  }

  /**
   * an `endpoints` notification as the frames it is sent in: one when its views fit a part, else parts in order. A full list's parts
   * share a `sync` and only the first says `full`, so a bridge that knows no sync applies the first as full and the rest as deltas. A
   * delta's renames, which apply together, stay in one frame whatever its size
   */
  private endpointFrames(params: { machine: string; endpoints: RemoteView[]; full: boolean; released?: boolean }, own: boolean | undefined): string[] {
    const frame = (extra: Record<string, unknown>) =>
      JSON.stringify({ jsonrpc: "2.0", method: "endpoints", params: { ...params, ...extra, ...(own === undefined ? {} : { own }) } })
    let parts: RemoteView[][]
    try {
      parts = endpointParts(params.endpoints)
    } catch (error) {
      this.deps.log?.("relay_action", { account: this.account, machine: params.machine, method: "endpoints", code: "too_large", error: String(error) })
      throw error
    }
    if (parts.length === 1) return [frame({})]
    if (!params.full) {
      const { together, rest } = renameGroup(params.endpoints)
      return [
        ...(together.length ? [frame({ endpoints: together })] : []),
        ...(rest.length ? endpointParts(rest).map((endpoints) => frame({ endpoints })) : []),
      ]
    }
    if (parts.length > SYNC_PARTS) {
      const error = new RelayError("too_large", `${params.machine} lists ${params.endpoints.length} endpoints, over ${SYNC_PARTS} parts`)
      this.deps.log?.("relay_action", { account: this.account, machine: params.machine, method: "endpoints", code: "too_large", error: error.message })
      throw error
    }
    const id = newId("sync")
    return parts.map((endpoints, i) => frame({ endpoints, full: i === 0, sync: { id, part: i + 1, parts: parts.length } }))
  }

  /** a paged hello's `endpoints`: whole machines while they fit one part, in order; every other machine follows the response as its own full list */
  private helloParts(views: RemoteView[]): { endpoints: RemoteView[]; follow: Map<string, RemoteView[]> } {
    const byMachine = new Map<string, RemoteView[]>()
    for (const view of views) {
      const list = byMachine.get(view.machine)
      if (list) list.push(view)
      else byMachine.set(view.machine, [view])
    }
    const endpoints: RemoteView[] = []
    const follow = new Map<string, RemoteView[]>()
    let bytes = 0
    for (const [name, rows] of byMachine) {
      const size = rows.reduce((sum, view) => sum + encoder.encode(JSON.stringify(view)).length + 1, 0)
      if (endpoints.length + rows.length <= PART_VIEWS && bytes + size <= PART_BYTES) {
        endpoints.push(...rows)
        bytes += size
      } else follow.set(name, rows)
    }
    return { endpoints, follow }
  }

  /** the machines of other members than the grant's, which a bridge shows under the account handle */
  private othersOf(grant: HubGrant, except: string): string[] {
    return this.deps.sql
      .all<{ name: string }>(`SELECT name FROM machines WHERE name != ? AND actor_id IS NOT ?`, except, grant.actorId ?? null)
      .map((row) => row.name)
  }

  private fleet(event: Record<string, unknown>): void {
    const at = new Date(this.now()).toISOString()
    let frame: string | null = null
    for (const socket of this.deps.sockets()) {
      if (!socket.conn.watching) continue
      frame ??= JSON.stringify({ jsonrpc: "2.0", method: "fleet", params: { at, ...event } })
      this.writeText(socket, frame)
    }
    const dash = this.deps.dashboard ? dashboardEvent(event, at) : null
    if (dash) this.dash(dash)
  }

  private dash(event: DashboardEvent): void {
    try {
      this.deps.dashboard?.(event)
    } catch {
      this.deps.log?.("relay_dashboard_failed", { account: this.account })
    }
  }

  private write(socket: HubSocket, value: unknown): void {
    if (this.gone.has(socket.conn.id)) return
    this.writeText(socket, JSON.stringify(value))
  }

  private writeText(socket: HubSocket, text: string): void {
    if (this.gone.has(socket.conn.id)) return
    try {
      socket.send(text)
    } catch {
      this.deps.log?.("relay_send_failed", { account: this.account, machine: socket.conn.machine })
    }
  }

  private save(socket: HubSocket): void {
    if (this.transient.has(socket)) return
    this.deps.save(socket)
  }

  private waitMs(socket: HubSocket, value: unknown): number {
    if (value === undefined) return 0
    if (typeof value !== "number" || !Number.isFinite(value) || value < 0) throw new RelayError("invalid_params", "wait_s must be a number of seconds")
    return Math.min(value, this.waitCapS(socket)) * 1000
  }

  /** the longest wait a call on this socket may ask for: its transport's long-poll cap (SPEC 14.1) */
  private waitCapS(socket: HubSocket): number {
    return this.mcpSockets.has(socket) ? Math.min(50, this.limits.mcpWaitS) : this.transient.has(socket) ? this.limits.httpWaitS : LIMITS.waitMaxS
  }

  private wake(endpoint: string): void {
    const set = this.waiters.get(endpoint)
    if (!set) return
    this.waiters.delete(endpoint)
    for (const fn of set) fn()
  }

  private waitFor(endpoint: string, ms: number, socket: HubSocket): Promise<void> {
    return new Promise((resolve) => {
      const done = () => {
        clearTimeout(timer)
        this.waiters.get(endpoint)?.delete(done)
        resolve()
      }
      const timer = setTimeout(done, ms)
      let set = this.waiters.get(endpoint)
      if (!set) {
        set = new Set()
        this.waiters.set(endpoint, set)
      }
      set.add(done)
      if (this.gone.has(socket.conn.id)) done()
    })
  }

  private async awaitReply(socket: HubSocket, me: string, request: string, ms: number, sent?: object): Promise<unknown> {
    const core = this.relay
    const deadline = Date.now() + ms
    for (;;) {
      let reply = core.replyTo(me, request)
      if (this.deps.objDirectory && reply && core.isObjectiveMessage(reply)) {
        await this.objListMembers()
        this.checkBinding(socket)
        reply = core.replyTo(me, request)
      }
      if (reply && core.canReceiveObjective(me, reply)) {
        core.ack(me, [reply.seq])
        return { ...sent, id: request, reply }
      }
      if (core.requestExpired(request)) return { ...sent, id: request, expired: true }
      if (this.gone.has(socket.conn.id) || Date.now() >= deadline) return { ...sent, id: request, pending: true }
      await this.waitFor(me, deadline - Date.now(), socket)
    }
  }

  // connections and machines

  /** whether a bridge of `machine` may link now: fewer than `bridgeHandshakes` other machines' links are still on their first full mirror */
  private admitHandshake(id: string, machine: string): boolean {
    const now = this.now()
    let others = 0
    for (const [key, link] of this.handshakes) {
      if (now - link.at >= HANDSHAKE_MS) this.handshakes.delete(key)
      else if (link.machine !== machine) others++
    }
    if (others >= this.limits.bridgeHandshakes) return false
    this.handshakes.set(id, { machine, at: now })
    return true
  }

  /** a refused bridge's wait: its link is spread over one round of `bridgeHandshakes` per bridge machine the account has */
  private handshakeNotice(): RolloutNotice {
    const bridges = one<{ n: number }>(this.deps.sql, `SELECT COUNT(*) AS n FROM machines WHERE kind = 'bridge'`)?.n ?? 0
    const rounds = Number.isFinite(this.limits.bridgeHandshakes) ? Math.ceil(bridges / Math.max(1, this.limits.bridgeHandshakes)) : 1
    const jitter = Math.min(HANDSHAKE_JITTER_S.max, Math.max(HANDSHAKE_JITTER_S.min, rounds * HANDSHAKE_JITTER_S.perRound))
    return { id: this.instance, wait_s: jitter + 60, poll_s: 5, jitter_s: jitter }
  }

  /** tells the socket to wait for the rollout, then closes it with 4012 */
  private turnAway(socket: HubSocket, notice: RolloutNotice): void {
    this.write(socket, { jsonrpc: "2.0", method: "rollout", params: notice })
    socket.close(ROLLOUT_CLOSE, "the hub is updating")
    this.release(socket, false)
  }

  /** before a planned shutdown: every socket is told to wait for the rollout and closed with 4012; answers how many were */
  drain(notice: Partial<RolloutNotice> = {}): number {
    const sockets = this.deps.sockets().filter((socket) => !this.gone.has(socket.conn.id))
    const bridges = sockets.filter((socket) => socket.conn.role === "bridge").length
    const jitter = Math.min(HANDSHAKE_JITTER_S.max, Math.max(HANDSHAKE_JITTER_S.min, Math.ceil(bridges / 10)))
    const full = { id: this.instance, wait_s: 300, poll_s: 2, jitter_s: jitter, ...notice }
    for (const socket of sockets) this.turnAway(socket, full)
    return sockets.length
  }

  private kick(socket: HubSocket, reason: string, code = 1008): void {
    this.write(socket, { jsonrpc: "2.0", method: "revoked", params: { reason } })
    socket.close(code, reason)
    this.release(socket, false)
  }

  /** whether a bridge other than the connection `except` holds `machine` */
  private liveBridge(machine: string, except: string): boolean {
    return this.deps.sockets().some((s) => s.conn.id !== except && s.conn.role === "bridge" && s.conn.machine === machine && !this.gone.has(s.conn.id))
  }

  private release(socket: HubSocket, replaced: boolean): void {
    const conn = socket.conn
    if (this.gone.has(conn.id)) return
    this.gone.add(conn.id)
    this.chatLinks.delete(conn.id)
    this.handshakes.delete(conn.id)
    if (conn.role === "new" || !this.core) return
    const core = this.core
    const bound = this.boundMachine(conn)
    if (conn.role === "client" && conn.endpoint) {
      const endpoint = conn.endpoint
      core.disconnect(endpoint)
      const machine = core.machineOf(endpoint)
      if (machine && one<{ kind: string }>(this.deps.sql, `SELECT kind FROM machines WHERE name = ?`, machine)?.kind === "bridge") {
        for (const delivery of core.adoptClaimed(machine, endpoint)) this.route(delivery.seq, delivery.endpoint)
      }
      this.wake(endpoint)
      const view = core.whoami(endpoint)
      this.fleet({ type: "presence", machine: conn.machine, endpoint: view.address, presence: view.presence })
      this.announceEndpoint(endpoint)
    } else if (conn.role === "bridge" && conn.machine) {
      if (conn.chatSources) this.deps.sql.all(`DELETE FROM hub_chat_sources WHERE machine = ? AND link = ?`, conn.machine, conn.id)
      if (!replaced && !this.liveBridge(conn.machine, conn.id)) this.announce(conn.machine, core.markOffline(conn.machine), false)
    }
    if (bound) this.deps.sql.all(`UPDATE machines SET last_seen = ? WHERE name = ?`, this.now(), bound)
    conn.role = "new"
    delete conn.chatSync
    delete conn.chatSources
    delete conn.grantBinding
    conn.endpoint = null
    conn.subscribed = false
    conn.watching = false
    if (!this.transient.has(socket)) {
      try {
        this.deps.save(socket)
      } catch {}
    }
  }

  /** the machine a bridge or agent client connection holds; a human's or observer's machine is only a namespace */
  private boundMachine(conn: HubConn): string | null {
    if (!conn.machine || !this.core) return null
    if (conn.role === "bridge") return conn.machine
    return conn.role === "client" && conn.endpoint !== null && this.core.machineOf(conn.endpoint) === conn.machine ? conn.machine : null
  }

  /** machines a live connection holds */
  private liveMachines(): Set<string> {
    const live = new Set<string>()
    for (const socket of [...this.deps.sockets(), ...this.transient]) {
      const machine = this.gone.has(socket.conn.id) ? null : this.boundMachine(socket.conn)
      if (machine) live.add(machine)
    }
    return live
  }

  /** bindings, then names a revoke left behind (kind `revoked`) */
  /** a read-only view of the account for a dashboard: its machines, listed endpoints and their latest activity; historic agents only with `historic` */
  overview(activity = 20, options: { historic?: boolean } = {}): { machines: MachineRow[]; endpoints: EndpointView[]; activity: ActivityRow[] } {
    const endpoints = this.relay.list({ historic: options.historic === true })
    return { machines: this.machineList(), endpoints, activity: this.relay.activity({ limit: activity, among: endpoints.map((e) => e.id) }) }
  }

  /** the account's topics for a dashboard: subscribers, rate and the newest retained messages, never a body */
  topicBoard(): TopicBoardRow[] {
    return this.deps.topics === false ? [] : this.relay.topicBoard()
  }

  /**
   * an operator's aggregate numbers of the account: endpoint, machine, message and delivery counts, and weekly message counts from the
   * week holding `since`; never a body, address, label or name
   */
  stats(since: number): HubStats {
    const now = this.now()
    const sql = hubStatsSql(this.deps.sql, since, now)
    const { online, idle, hibernated, active } = this.relay.endpointCounts([now - DAY_MS, now - 7 * DAY_MS, now - 42 * DAY_MS])
    return {
      ...sql,
      endpoints: { ...sql.endpoints, online, idle, hibernated, offline: Math.max(0, sql.endpoints.total - online - idle - hibernated) },
      active: { d1: active[0]!, d7: active[1]!, d42: active[2]! },
      machines: { ...sql.machines, online: this.liveMachines().size },
    }
  }

  /**
   * a read-only graph for a dashboard: listed endpoints, spawn edges among them, and message counts per sender and recipient; never a body.
   * Historic agents, and the edges touching them, only with `historic`
   */
  graph(minutes = GRAPH_MINUTES, options: { historic?: boolean } = {}): HubGraph {
    const window = Math.min(Math.max(1, Math.floor(Number.isFinite(minutes) ? minutes : GRAPH_MINUTES)), GRAPH_MINUTES_MAX)
    const endpoints = this.relay.list({ historic: options.historic === true })
    const byId = new Map(endpoints.map((e) => [e.id, e.address]))
    const listed = new Set(byId.values())
    const nodes: GraphNode[] = endpoints.map((e) => ({
      address: e.address,
      kind: e.kind,
      harness: e.harness,
      title: e.title,
      presence: e.presence,
      status: e.status,
      last_seen: e.last_seen,
      parent: e.parent ?? null,
      ...(e.wake !== undefined ? { wake: e.wake } : {}),
      ...(e.waking ? { waking: true as const } : {}),
      ...(e.historic ? { historic: true as const } : {}),
    }))
    const edges: GraphEdge[] = nodes.flatMap((n) =>
      n.parent && n.parent !== n.address && listed.has(n.parent) ? [{ kind: "spawn" as const, from: n.parent, to: n.address }] : [],
    )
    const since = this.now() - window * 60_000
    const pairs = this.deps.sql.all<{ from_ep: string; to_ep: string; n: number; last: number }>(
      `SELECT from_ep, to_ep, COUNT(*) AS n, MAX(at) AS last FROM (
         SELECT from_ep, to_ep, at FROM pair_events WHERE at > ? UNION ALL SELECT from_ep, to_ep, at FROM local_events WHERE at > ?
       ) GROUP BY from_ep, to_ep`,
      since,
      since,
    )
    const traffic: GraphEdge[] = pairs.flatMap((row) => {
      const from = byId.get(row.from_ep)
      const to = byId.get(row.to_ep)
      return from && to && from !== to ? [{ kind: "message" as const, from, to, count: row.n, last_at: iso(row.last)! }] : []
    })
    edges.push(...traffic.sort((a, b) => a.from.localeCompare(b.from) || a.to.localeCompare(b.to)))
    const actors = new Map(this.deps.sql.all<{ name: string; actor_id: string | null }>(`SELECT name, actor_id FROM machines`).map((r) => [r.name, r.actor_id]))
    const machines = this.machineList().map((m) => ({ ...m, actor: actors.get(m.name) ?? null }))
    return { minutes: window, machines, nodes, edges }
  }

  private machineList(): MachineRow[] {
    const sockets = this.deps.sockets().filter((s) => !this.gone.has(s.conn.id))
    const bound = this.deps.sql
      .all<{ name: string; kind: string; created_at: number; last_seen: number | null; wake_url: string | null }>(
        `SELECT name, kind, created_at, last_seen, wake_url FROM machines ORDER BY name`,
      )
      .map((row) => ({
        name: row.name,
        kind: row.kind,
        online: sockets.some((s) => this.boundMachine(s.conn) === row.name),
        bridge: sockets.some((s) => s.conn.role === "bridge" && s.conn.machine === row.name),
        created_at: iso(row.created_at),
        last_seen: iso(row.last_seen),
        wake: row.wake_url !== null,
      }))
    const revoked = this.deps.sql
      .all<{ name: string; at: number }>(`SELECT name, at FROM machine_tombstones WHERE name NOT IN (SELECT name FROM machines) ORDER BY name`)
      .map((row) => ({ name: row.name, kind: "revoked", online: false, bridge: false, created_at: null, last_seen: iso(row.at) }))
    return [...bound, ...revoked]
  }

  /**
   * only the token the machine is bound to, a full login of the member who bound it, or an admin may release it (or a revoked token's name);
   * while no connection holds a bound machine, any credential of that member may too, so a rotated token releases what the old one bound
   */
  private releaseMachine(caller: HubSocket, name: unknown): unknown {
    const core = this.relay
    if (typeof name !== "string" || !MACHINE_NAME.test(name)) throw new RelayError("invalid_params", "name is a machine name")
    const bound = one<{ token_id: string; actor_id: string | null }>(this.deps.sql, `SELECT token_id, actor_id FROM machines WHERE name = ?`, name)
    const tomb = bound ? undefined : one<{ actor_id: string | null }>(this.deps.sql, `SELECT actor_id FROM machine_tombstones WHERE name = ?`, name)
    if (!bound && !tomb) throw new RelayError("not_found", `no machine ${name}`)
    const grant = caller.conn.grant
    const member = !!bound && bound.actor_id !== null && grant.actorId === bound.actor_id
    if (!(bound?.token_id === grant.tokenId || fullOf(grant, (bound ?? tomb)!.actor_id) || accountAdmin(grant) || (member && !this.liveMachines().has(name)))) {
      core.record("refuse", null, name, { code: "unauthorized", machine: name })
      throw new RelayError(
        "unauthorized",
        `only the token machine ${name} is bound to, a full login of the member who bound it, or an org owner or admin can release it${member ? "; any credential of that member can once it is offline" : ""}`,
      )
    }
    for (const socket of [...this.deps.sockets()]) {
      if (socket.conn.id !== caller.conn.id && this.boundMachine(socket.conn) === name) this.kick(socket, `machine ${name} was released`)
    }
    if (this.boundMachine(caller.conn) === name && caller.conn.role === "client") {
      caller.conn.endpoint = null
      this.save(caller)
    }
    const dropped = core.identityTransaction(() => {
      const count = core.dropMachine(name, { queue: true })
      this.deps.sql.all(`DELETE FROM hub_chat_sources WHERE machine = ?`, name)
      this.deps.sql.all(`DELETE FROM machines WHERE name = ?`, name)
      this.deps.sql.all(`DELETE FROM machine_wakes WHERE machine = ?`, name)
      this.deps.sql.all(`DELETE FROM machine_tombstones WHERE name = ?`, name)
      core.record("machine_release", null, name, { machine: name, endpoints: count })
      return count
    })
    this.stored = null
    this.toBridges(name, { machine: name, endpoints: [], full: true, released: true })
    this.dash({ type: "endpoints", at: new Date(this.now()).toISOString(), machine: name })
    this.deps.log?.("relay_action", { account: this.account, machine: name, method: "machine_release", code: "ok" })
    return { removed: name, endpoints: dropped }
  }

  /** releases client bindings with no live connection, idle for the `clientMachineIdleS` limit, with nothing queued and no unanswered ask open; bridge bindings never expire */
  private expireMachines(now: number): void {
    const core = this.relay
    const live = this.liveMachines()
    const idle = this.deps.sql.all<{ name: string }>(
      `SELECT name FROM machines WHERE kind = 'client' AND COALESCE(last_seen, created_at) <= ?`,
      now - this.limits.clientMachineIdleS * 1000,
    )
    for (const { name } of idle) {
      if (live.has(name)) continue
      const queued = one(
        this.deps.sql,
        `SELECT 1 FROM deliveries d JOIN endpoints e ON e.id = d.endpoint WHERE e.remote >= ? AND e.remote < ? AND d.acked_at IS NULL AND d.expires_at > ? LIMIT 1`,
        ...prefixRange(`${name}/`),
        now,
      )
      const asking = one(
        this.deps.sql,
        `SELECT 1 FROM messages m JOIN endpoints e ON e.id = m.from_ep WHERE e.remote >= ? AND e.remote < ? AND m.kind = 'request' AND m.expires_at > ?
         AND NOT EXISTS (SELECT 1 FROM messages r WHERE r.reply_to = m.id AND r.kind = 'reply') LIMIT 1`,
        ...prefixRange(`${name}/`),
        now,
      )
      if (queued || asking) continue
      const dropped = core.identityTransaction(() => {
        const count = core.dropMachine(name)
        this.deps.sql.all(`DELETE FROM machines WHERE name = ?`, name)
        this.deps.sql.all(`DELETE FROM machine_wakes WHERE machine = ?`, name)
        core.record("machine_expire", null, name, { machine: name, endpoints: count })
        return count
      })
      this.toBridges(name, { machine: name, endpoints: [], full: true, released: true })
      this.deps.log?.("relay_action", { account: this.account, machine: name, method: "machine_expire", code: "ok", endpoints: dropped })
    }
  }

  /** drops the tombstones past their age with nothing queued for their machine, and retires the rows and xinbox of each name still unbound */
  private forgetTombstones(now: number): void {
    const forgotten = this.relay.identityTransaction(() => {
      const names = this.deps.sql
        .all<{ name: string }>(
          `SELECT name FROM machine_tombstones WHERE at <= ? AND NOT EXISTS (SELECT 1 FROM deliveries d JOIN endpoints e ON e.id = d.endpoint
           WHERE e.remote >= machine_tombstones.name || '/' AND e.remote < machine_tombstones.name || '0' AND d.acked_at IS NULL AND d.expires_at > ?)`,
          now - (LIMITS.ttlMaxS + LIMITS.purgeAfterS) * 1000,
          now,
        )
        .map((row) => row.name)
      const unbound = names.filter((name) => !one(this.deps.sql, `SELECT 1 FROM machines WHERE name = ?`, name))
      for (const name of unbound) this.relay.record("machine_forget", null, name, { machine: name, endpoints: this.relay.dropMachine(name, { queue: true }) })
      if (names.length) this.deps.sql.all("DELETE FROM machine_tombstones WHERE name IN (SELECT value FROM json_each(?))", JSON.stringify(names))
      return unbound
    })
    for (const name of forgotten) this.toBridges(name, { machine: name, endpoints: [], full: true, released: true })
  }

  /** the hub_state keys (`denied:<tokenId>`) of tokens revoked lately, to when; loaded once per object lifetime */
  private deniedGrants(): Map<string, number> {
    this.denied ??= new Map(
      this.deps.sql.all<{ key: string; value: number }>(`SELECT key, value FROM hub_state WHERE key LIKE ?`, `${DENIED}%`).map((row) => [row.key, row.value]),
    )
    return this.denied
  }

  /** a token revoked lately is refused even when the host accepted its grant before the revoke reached the object */
  private refuseDenied(socket: HubSocket): void {
    const at = this.deniedGrants().get(DENIED + socket.conn.grant.tokenId)
    if (at === undefined || at <= this.now() - this.limits.deniedS * 1000) return
    this.kick(socket, "the token was revoked")
    throw new RelayError("unauthorized", "the token was revoked")
  }

  private tx<T>(fn: () => T): T {
    return this.deps.transaction ? this.deps.transaction(fn) : fn()
  }

  private state(key: string): number | null {
    return one<{ value: number }>(this.deps.sql, `SELECT value FROM hub_state WHERE key = ?`, key)?.value ?? null
  }

  private setState(key: string, value: number): void {
    this.deps.sql.all(`INSERT OR REPLACE INTO hub_state (key, value) VALUES (?, ?)`, key, value)
  }

  /**
   * a held cross-account message its account's human released (the host claimed the hold first): the rest of that side's path, with
   * every check run again and only the gate skipped. Egress sends as the stored sender with the time left, under the hold id its sender
   * got, and with the message's own client id, so the peer answers both a retried release and the sender's retry of the original as the
   * duplicate. Ingress runs xreceive again
   */
  async xrelease(hold: XRelease): Promise<SendResult | XDelivered> {
    if (hold.side === "ingress") return this.xreceive(hold.from_account, hold.message, true, hold.hold_id)
    const msg = hold.message
    const left = Math.ceil((msg.expires_at - this.now()) / 1000)
    if (left < 1) throw new RelayError("invalid_params", "the held message expired")
    const send: Params = {
      to: `${hold.peer}/${msg.to.endsWith("/") ? `${msg.to}me` : msg.to}`,
      body: msg.body,
      kind: msg.kind,
      thread: msg.thread,
      ...(msg.reply_to ? { reply_to: msg.reply_to } : {}),
      ttl_s: Math.min(left, LIMITS.ttlMaxS),
    }
    const result = await this.xsend(hold.sender, send, { tty: msg.from.human, hop: msg.hop, judged: true, clientId: msg.client_id, id: hold.hold_id })
    this.afterCommit("xsend", () => this.surface(), hold.hold_id)
    return result
  }

  /** a status message from the relay to one of this account's endpoints (a held message's sender), pushed to its bridge */
  xnotice(endpoint: string, text: string, hold?: string): void {
    const seq = this.relay.judgeNoticeTo(endpoint, text)
    this.afterCommit("judge_notice", () => this.route(seq, endpoint), hold)
  }
}

const MACHINE_WAKE_URL_CHARS = 2048

/** a machine's waker calls: when the next may be made, the failures in a row, the running call, and a decline holding calls for its message and sender */
type WakeState = { next: number; fails: number; call?: string; declined: { reason: WakeDecline; message: string; from: string; until: number | null } | null }
const MACHINE_WAKE_TIMEOUT_MS = 10_000

/** an https URL, or http to this host, with no credentials in it */
function wakeUrl(value: string): boolean {
  let url: URL
  try {
    url = new URL(value)
  } catch {
    return false
  }
  if (url.username || url.password) return false
  if (url.protocol === "https:") return true
  return url.protocol === "http:" && (url.hostname === "localhost" || url.hostname === "127.0.0.1" || url.hostname === "[::1]")
}

/** HMAC-SHA256 of `text` under `secret`, hex, with WebCrypto (Bun and Workers both have it) */
async function hmacHex(secret: string, text: string): Promise<string> {
  const encoder = new TextEncoder()
  const key = await crypto.subtle.importKey("raw", encoder.encode(secret), { name: "HMAC", hash: "SHA-256" }, false, ["sign"])
  const signature = new Uint8Array(await crypto.subtle.sign("HMAC", key, encoder.encode(text)))
  return Array.from(signature, (byte) => byte.toString(16).padStart(2, "0")).join("")
}

/** a 403 answer's `{"declined": "<reason>"}`, or null */
async function declineOf(response: { text?: () => Promise<string> }): Promise<WakeDecline | null> {
  try {
    return wakeDeclineOf((JSON.parse((await response.text?.()) ?? "") as { declined?: unknown }).declined)
  } catch {
    return null
  }
}
